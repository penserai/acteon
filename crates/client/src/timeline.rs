//! Typed helpers for the independent tenant timeline API.
use crate::{ActeonClient, Error, PlatformOperation};
use acteon_core::timeline::{
    AppendEventReceipt, AppendTimelineEvent, ChangeReceipt, TimelineChange, TimelineEvent,
    TimelinePage, TimelineQuery,
};
impl ActeonClient {
    /// Append a single event without constructing a CDC envelope.
    ///
    /// Supply a stable `event_id` and `occurred_at` on `event` for idempotent retries.
    pub async fn append_timeline_event(
        &self,
        event: &AppendTimelineEvent,
    ) -> Result<AppendEventReceipt, Error> {
        let body = serde_json::json!({"event": event});
        let result = self
            .platform_request(PlatformOperation::TimelineAppend, &[], &[], Some(&body))
            .await?;
        serde_json::from_value(result).map_err(|e| Error::Deserialization(e.to_string()))
    }
    /// Append a batch of 1–500 events without constructing CDC envelopes.
    pub async fn append_timeline_events(
        &self,
        events: &[AppendTimelineEvent],
    ) -> Result<serde_json::Value, Error> {
        let body = serde_json::json!({"events": events});
        self.platform_request(
            PlatformOperation::TimelineAppendBatch,
            &[],
            &[],
            Some(&body),
        )
        .await
    }
    pub async fn ingest_timeline_change(
        &self,
        change: &TimelineChange,
    ) -> Result<ChangeReceipt, Error> {
        let body = serde_json::json!({"change":change});
        let result = self
            .platform_request(PlatformOperation::TimelineIngest, &[], &[], Some(&body))
            .await?;
        serde_json::from_value(result).map_err(|e| Error::Deserialization(e.to_string()))
    }
    pub async fn query_timeline(&self, query: &TimelineQuery) -> Result<TimelinePage, Error> {
        let body = serde_json::json!({"query":query});
        let result = self
            .platform_request(PlatformOperation::TimelineQuery, &[], &[], Some(&body))
            .await?;
        serde_json::from_value(result).map_err(|e| Error::Deserialization(e.to_string()))
    }
    pub async fn get_timeline_event(
        &self,
        source: &str,
        event_id: &str,
    ) -> Result<Option<TimelineEvent>, Error> {
        match self
            .platform_request(
                PlatformOperation::TimelineGet,
                &[("source", source), ("eventId", event_id)],
                &[],
                None,
            )
            .await
        {
            Ok(value) => serde_json::from_value(value)
                .map(Some)
                .map_err(|e| Error::Deserialization(e.to_string())),
            Err(Error::Http { status: 404, .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
