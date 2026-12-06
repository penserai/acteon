use super::*;

// =============================================================================
// SSE consumers — generic topic subscribe + typed stream-id tail
// =============================================================================

/// Query params for [`ActeonClient::consume_bus_subscription`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct ConsumeBusTopic {
    /// Full Kafka topic name (`namespace.tenant.name`).
    pub topic: String,
    /// `earliest` or `latest` (default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Opt-in best-effort reconnect on disconnect. When set, the
    /// consumer wraps the underlying SSE stream with exponential
    /// backoff and resubscribes from `latest` on each reconnect — a
    /// `BusConsumeItem::Reconnected` is yielded so callers can resync
    /// state. Note that resume from `latest` means messages produced
    /// during the disconnect window are dropped; workloads that
    /// require lossless delivery should use Phase 2 durable
    /// subscriptions with manual ack instead.
    #[serde(skip)]
    pub reconnect: Option<ReconnectConfig>,
}

/// Configuration for the client-side reconnect wrapper around a bus
/// subscription. Defaults: 500ms initial backoff, 30s cap, infinite
/// retries.
#[derive(Debug, Clone)]
pub struct ReconnectConfig {
    /// Initial sleep before the first reconnect attempt.
    pub initial_backoff_ms: u64,
    /// Cap for the exponential backoff.
    pub max_backoff_ms: u64,
    /// Hard ceiling on reconnect attempts. `None` is "retry forever
    /// (until the caller drops the stream)". Counter resets after a
    /// successful read.
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 500,
            max_backoff_ms: 30_000,
            max_attempts: None,
        }
    }
}

/// A single Kafka record observed by a bus subscription consumer.
/// Mirrors the wire shape of `acteon_bus::BusMessage` without taking
/// a dependency on the bus crate from the client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusConsumedMessage {
    pub topic: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub partition: Option<i32>,
    #[serde(default)]
    pub offset: Option<i64>,
    #[serde(default)]
    pub timestamp: Option<DateTime<Utc>>,
}

/// Yielded items from [`BusConsumeStream`]. The `bus.message` event
/// becomes [`BusConsumeItem::Message`]; `bus.error` becomes
/// [`BusConsumeItem::Error`]; SSE comments surface as [`BusConsumeItem::KeepAlive`]
/// so consumers can use them as a liveness signal.
///
/// `Reconnected` is only emitted when [`ConsumeBusTopic::reconnect`]
/// is set; it carries the backoff that ran before the new connection
/// landed so callers can attribute downstream gaps and rebuild any
/// per-record state.
#[derive(Debug)]
#[non_exhaustive]
pub enum BusConsumeItem {
    /// A consumed Kafka record.
    Message(Box<BusConsumedMessage>),
    /// Server-side error event (`bus.error`).
    Error { message: String },
    /// SSE keep-alive comment.
    KeepAlive,
    /// Best-effort reconnect succeeded. Subsequent messages may have
    /// gaps versus the pre-disconnect cursor — callers that need
    /// lossless delivery should use Phase 2 durable subscriptions.
    Reconnected { backoff_ms: u64, attempt: u32 },
}

/// Async stream of [`BusConsumeItem`]s from the SSE subscription
/// endpoint. Created via [`ActeonClient::consume_bus_subscription`].
pub struct BusConsumeStream {
    inner: Pin<Box<dyn Stream<Item = Result<BusConsumeItem, Error>> + Send>>,
}

impl Stream for BusConsumeStream {
    type Item = Result<BusConsumeItem, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Yielded items from [`BusStreamConsumeStream`]. Closes the underlying
/// HTTP connection after a [`BusStreamItem::End`] is observed.
#[derive(Debug)]
pub enum BusStreamItem {
    /// A typed `StreamChunk` envelope.
    Chunk(Box<acteon_core::StreamChunk>),
    /// Terminal `StreamEnd` marker. Stream closes after this.
    End(Box<acteon_core::StreamEnd>),
    /// Server-side error event (`bus.stream.error`).
    Error { message: String },
    /// SSE keep-alive comment.
    KeepAlive,
}

/// Async stream of [`BusStreamItem`]s from the per-stream SSE endpoint.
/// Created via [`ActeonClient::consume_bus_stream`].
pub struct BusStreamConsumeStream {
    inner: Pin<Box<dyn Stream<Item = Result<BusStreamItem, Error>> + Send>>,
}

impl Stream for BusStreamConsumeStream {
    type Item = Result<BusStreamItem, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

impl ActeonClient {
    /// Consume a bus subscription via SSE
    /// (`GET /v1/bus/subscribe/{subscription_id}`). Yields one item
    /// per Kafka record on the underlying topic.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), acteon_client::Error> {
    /// use acteon_client::{ActeonClient, BusConsumeItem, ConsumeBusTopic};
    /// use futures::StreamExt;
    ///
    /// let client = ActeonClient::new("http://localhost:8080");
    /// let mut stream = client
    ///     .consume_bus_subscription(
    ///         "agent-A",
    ///         &ConsumeBusTopic {
    ///             topic: "agents.demo.events".into(),
    ///             from: Some("earliest".into()),
    ///             reconnect: None,
    ///         },
    ///     )
    ///     .await?;
    /// while let Some(item) = stream.next().await {
    ///     match item? {
    ///         BusConsumeItem::Message(msg) => println!("offset {:?}", msg.offset),
    ///         BusConsumeItem::Error { message } => eprintln!("server error: {message}"),
    ///         BusConsumeItem::KeepAlive => {}
    ///         // `BusConsumeItem` is `#[non_exhaustive]` — newer SDK
    ///         // versions may add variants like `Reconnected` (see
    ///         // `ConsumeBusTopic::reconnect`).
    ///         _ => {}
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn consume_bus_subscription(
        &self,
        subscription_id: &str,
        params: &ConsumeBusTopic,
    ) -> Result<BusConsumeStream, Error> {
        if let Some(reconnect) = params.reconnect.clone() {
            // Reconnect always resumes from `latest` — Phase 1 has no
            // per-partition offset seek, so the alternative would be
            // replaying the topic backlog after every blip. Callers
            // who need lossless delivery should layer Phase 2
            // durable subscriptions on top.
            let mut first_params = params.clone();
            first_params.reconnect = None;
            let resume_params = ConsumeBusTopic {
                topic: params.topic.clone(),
                from: Some("latest".into()),
                reconnect: None,
            };
            return Ok(reconnecting_consume_stream(
                self.clone(),
                subscription_id.to_string(),
                first_params,
                resume_params,
                reconnect,
            ));
        }
        let resp = self.open_bus_subscribe(subscription_id, params).await?;
        let inner = sse_envelope_stream(resp).map(parse_bus_subscribe_envelope);
        Ok(BusConsumeStream {
            inner: Box::pin(inner),
        })
    }

    async fn open_bus_subscribe(
        &self,
        subscription_id: &str,
        params: &ConsumeBusTopic,
    ) -> Result<reqwest::Response, Error> {
        let url = format!(
            "{}/v1/bus/subscribe/{}",
            self.base_url,
            encode_segment(subscription_id),
        );
        let resp = self
            .add_auth(self.client.get(&url))
            .query(params)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(map_error(resp).await);
        }
        Ok(resp)
    }

    /// Consume a typed stream via SSE
    /// (`GET /v1/bus/streams/{conversation_id}/{stream_id}`).
    /// Server filters records by `(envelope_kind, conversation_id,
    /// stream_id)` so this stream only emits chunks for the requested
    /// stream id and closes after the terminal `StreamEnd`.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), acteon_client::Error> {
    /// use acteon_client::{ActeonClient, BusStreamItem};
    /// use futures::StreamExt;
    ///
    /// let client = ActeonClient::new("http://localhost:8080");
    /// let mut stream = client
    ///     .consume_bus_stream("thread-1", "stream-42")
    ///     .await?;
    /// while let Some(item) = stream.next().await {
    ///     match item? {
    ///         BusStreamItem::Chunk(c) => println!("chunk {} len {}", c.chunk_seq, c.body.to_string().len()),
    ///         BusStreamItem::End(e) => {
    ///             println!("stream ended: {:?}", e.status);
    ///             break;
    ///         }
    ///         BusStreamItem::Error { message } => eprintln!("server error: {message}"),
    ///         BusStreamItem::KeepAlive => {}
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn consume_bus_stream(
        &self,
        conversation_id: &str,
        stream_id: &str,
    ) -> Result<BusStreamConsumeStream, Error> {
        let url = self.bus_stream_consume_url(conversation_id, stream_id);
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(map_error(resp).await);
        }
        let inner = sse_envelope_stream(resp).map(parse_bus_stream_envelope);
        Ok(BusStreamConsumeStream {
            inner: Box::pin(inner),
        })
    }
}

pub(super) fn parse_bus_subscribe_envelope(
    envelope: Result<SseEnvelope, Error>,
) -> Result<BusConsumeItem, Error> {
    match envelope? {
        SseEnvelope::Frame(frame) => {
            let event = frame.event.as_deref().unwrap_or("message");
            match event {
                "bus.message" | "message" => {
                    let msg: BusConsumedMessage =
                        serde_json::from_str(&frame.data).map_err(|e| {
                            Error::Deserialization(format!("invalid bus.message payload: {e}"))
                        })?;
                    Ok(BusConsumeItem::Message(Box::new(msg)))
                }
                "bus.error" => Ok(BusConsumeItem::Error {
                    message: extract_error_message(&frame.data),
                }),
                other => Err(Error::Deserialization(format!(
                    "unexpected SSE event '{other}' on bus subscribe stream"
                ))),
            }
        }
        SseEnvelope::KeepAlive => Ok(BusConsumeItem::KeepAlive),
    }
}

pub(super) fn parse_bus_stream_envelope(
    envelope: Result<SseEnvelope, Error>,
) -> Result<BusStreamItem, Error> {
    match envelope? {
        SseEnvelope::Frame(frame) => {
            let event = frame.event.as_deref().unwrap_or("message");
            match event {
                "bus.stream.chunk" => {
                    let chunk: acteon_core::StreamChunk = serde_json::from_str(&frame.data)
                        .map_err(|e| {
                            Error::Deserialization(format!("invalid stream chunk payload: {e}"))
                        })?;
                    Ok(BusStreamItem::Chunk(Box::new(chunk)))
                }
                "bus.stream.end" => {
                    let end: acteon_core::StreamEnd =
                        serde_json::from_str(&frame.data).map_err(|e| {
                            Error::Deserialization(format!("invalid stream end payload: {e}"))
                        })?;
                    Ok(BusStreamItem::End(Box::new(end)))
                }
                "bus.stream.error" => Ok(BusStreamItem::Error {
                    message: extract_error_message(&frame.data),
                }),
                other => Err(Error::Deserialization(format!(
                    "unexpected SSE event '{other}' on bus stream consumer"
                ))),
            }
        }
        SseEnvelope::KeepAlive => Ok(BusStreamItem::KeepAlive),
    }
}

fn extract_error_message(data: &str) -> String {
    serde_json::from_str::<serde_json::Value>(data)
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(ToString::to_string))
        .unwrap_or_else(|| data.to_string())
}

/// Wrap repeated `consume_bus_subscription` calls in a single async
/// `Stream` so callers see a continuous feed across disconnects. The
/// first attempt uses `first_params` (which respects the caller's
/// `from`); subsequent reconnects use `resume_params` (always
/// `from=latest` — see the comment in `consume_bus_subscription`).
fn reconnecting_consume_stream(
    client: ActeonClient,
    subscription_id: String,
    first_params: ConsumeBusTopic,
    resume_params: ConsumeBusTopic,
    config: ReconnectConfig,
) -> BusConsumeStream {
    let stream = futures::stream::unfold(
        ReconnectState::Initial {
            client,
            subscription_id,
            first_params,
            resume_params,
            config,
            attempt: 0,
        },
        step_state,
    );

    BusConsumeStream {
        inner: Box::pin(stream),
    }
}

type ConsumeInner = Pin<Box<dyn Stream<Item = Result<BusConsumeItem, Error>> + Send>>;

pub(super) enum ReconnectState {
    /// Open the first subscription with the caller's `from`.
    Initial {
        client: ActeonClient,
        subscription_id: String,
        first_params: ConsumeBusTopic,
        resume_params: ConsumeBusTopic,
        config: ReconnectConfig,
        attempt: u32,
    },
    /// Pump the inner stream until it ends or errors.
    Active {
        client: ActeonClient,
        subscription_id: String,
        resume_params: ConsumeBusTopic,
        config: ReconnectConfig,
        attempt: u32,
        inner: ConsumeInner,
    },
}

#[allow(clippy::needless_continue)]
async fn step_state(
    mut state: ReconnectState,
) -> Option<(Result<BusConsumeItem, Error>, ReconnectState)> {
    use futures::StreamExt as _;
    loop {
        match state {
            ReconnectState::Initial {
                client,
                subscription_id,
                first_params,
                resume_params,
                config,
                attempt,
            } => match client
                .open_bus_subscribe(&subscription_id, &first_params)
                .await
            {
                Ok(resp) => {
                    let inner: ConsumeInner =
                        Box::pin(sse_envelope_stream(resp).map(parse_bus_subscribe_envelope));
                    state = ReconnectState::Active {
                        client,
                        subscription_id,
                        resume_params,
                        config,
                        attempt: 0,
                        inner,
                    };
                    continue;
                }
                Err(e) => {
                    return Some((
                        Err(e),
                        ReconnectState::Initial {
                            client,
                            subscription_id,
                            first_params,
                            resume_params,
                            config,
                            attempt,
                        },
                    ));
                }
            },
            ReconnectState::Active {
                client,
                subscription_id,
                resume_params,
                config,
                attempt,
                mut inner,
            } => match inner.next().await {
                Some(item) => {
                    return Some((
                        item,
                        ReconnectState::Active {
                            client,
                            subscription_id,
                            resume_params,
                            config,
                            attempt: 0,
                            inner,
                        },
                    ));
                }
                None => {
                    return reconnect(client, subscription_id, resume_params, config, attempt)
                        .await;
                }
            },
        }
    }
}

async fn reconnect(
    client: ActeonClient,
    subscription_id: String,
    resume_params: ConsumeBusTopic,
    config: ReconnectConfig,
    attempt: u32,
) -> Option<(Result<BusConsumeItem, Error>, ReconnectState)> {
    if let Some(max) = config.max_attempts
        && attempt >= max
    {
        return None;
    }
    let backoff_ms = backoff_for(attempt, &config);
    tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
    let next_attempt = attempt.saturating_add(1);
    match client
        .open_bus_subscribe(&subscription_id, &resume_params)
        .await
    {
        Ok(resp) => {
            let inner: ConsumeInner =
                Box::pin(sse_envelope_stream(resp).map(parse_bus_subscribe_envelope));
            Some((
                Ok(BusConsumeItem::Reconnected {
                    backoff_ms,
                    attempt: next_attempt,
                }),
                ReconnectState::Active {
                    client,
                    subscription_id,
                    resume_params,
                    config,
                    attempt: next_attempt,
                    inner,
                },
            ))
        }
        Err(e) => {
            // The reconnect HTTP call failed (server down, network
            // dead). Surface the error, bump the attempt counter,
            // and let the next poll try again. Bouncing back through
            // Active-with-empty-inner triggers the same reconnect
            // path on the next `step`.
            let empty: ConsumeInner =
                Box::pin(futures::stream::empty::<Result<BusConsumeItem, Error>>());
            Some((
                Err(e),
                ReconnectState::Active {
                    client,
                    subscription_id,
                    resume_params,
                    config,
                    attempt: next_attempt,
                    inner: empty,
                },
            ))
        }
    }
}

pub(super) fn backoff_for(attempt: u32, cfg: &ReconnectConfig) -> u64 {
    let exp = cfg
        .initial_backoff_ms
        .saturating_mul(1u64 << attempt.min(20));
    exp.min(cfg.max_backoff_ms)
}
