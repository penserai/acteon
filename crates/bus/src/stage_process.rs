//! Batch execution loop (`process_once`) and its helpers for [`ManagedStreamStage`].
use std::collections::BTreeMap;
use std::time::Duration;

use chrono::Utc;
use serde::{Serialize, de::DeserializeOwned};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    CAS_RETRIES, ManagedStreamStage, StreamCheckpointError, StreamInputFailure, StreamPoisonPolicy,
    StreamPosition, StreamQuarantinedInput, StreamStageError, StreamStageInput,
    StreamStageProcessError, StreamStageProcessor, StreamStageRecord, StreamStageResult,
    StreamStageSource, StreamStageSourceError, StreamStageTransition, bounded_error, normalized,
    quarantine_fits, validate_batch,
};

struct BatchCheckpointCommit<'a, S, O> {
    token: Uuid,
    revision: u64,
    transition: &'a StreamStageTransition<S, O>,
    positions: &'a [StreamPosition],
    quarantined: &'a [StreamQuarantinedInput],
    fresh_len: usize,
    recovered: usize,
    elapsed: u64,
}

impl<S, O> ManagedStreamStage<S, O>
where
    S: Clone + Serialize + DeserializeOwned + Send + Sync,
    O: Clone + Serialize + DeserializeOwned + Send + Sync,
{
    /// Run one bounded batch. Cancelling/dropping this future cannot roll back a
    /// storage write or broker acknowledgement; replacement workers reload state.
    pub async fn process_once<I, P, T>(
        &mut self,
        source: &mut T,
        processor: &P,
        cancel: &CancellationToken,
    ) -> Result<StreamStageResult, StreamStageError>
    where
        I: DeserializeOwned + Send + Sync,
        P: StreamStageProcessor<I, S, O>,
        T: StreamStageSource,
    {
        if source.identity() != self.source_identity {
            return Err(StreamStageError::DefinitionMismatch);
        }
        if cancel.is_cancelled() {
            return Ok(StreamStageResult::Cancelled {
                durable_generation: None,
            });
        }
        let token = match self.claim().await? {
            Ok(t) => t,
            Err(r) => return Ok(r),
        };
        if let Some(result) = self.process_replay(token, processor, cancel).await? {
            return Ok(result);
        }
        let records = match self.receive_batch(token, source, cancel).await? {
            Ok(records) => records,
            Err(early) => return Ok(early),
        };
        validate_batch(&records, &self.config)?;
        let fresh = self.filter_fresh_records(&records);
        let recovered = records.len() - fresh.len();
        if let Some(retry) = &self.managed().retry
            && !fresh.is_empty()
            && !fresh.iter().any(|r| r.position == retry.anchor)
        {
            self.release(token).await?;
            return Err(StreamStageError::RetryAnchorMissing);
        }

        let mut transition = None;
        let mut quarantined = Vec::new();
        let mut elapsed = 0;
        if !fresh.is_empty() {
            let anchor = self
                .managed()
                .retry
                .as_ref()
                .map_or_else(|| fresh[0].position.clone(), |r| r.anchor.clone());
            let inputs = match self.decode_fresh_inputs::<I, _>(token, &fresh).await? {
                Ok((inputs, q)) => {
                    quarantined = q;
                    inputs
                }
                Err(early) => return Ok(early),
            };
            self.begin_attempt(token, &anchor).await?;
            match self
                .execute_processor_batch(token, processor, &inputs, cancel)
                .await?
            {
                Ok((t, ms)) => {
                    transition = Some(t);
                    elapsed = ms;
                }
                Err(early) => return Ok(early),
            }
        }

        let positions = self.validate_source_positions(source, &records).await?;
        let revision = self.managed().revision;
        let durable = if let Some(t) = transition {
            match self
                .commit_batch_checkpoint(BatchCheckpointCommit {
                    token,
                    revision,
                    transition: &t,
                    positions: &positions,
                    quarantined: &quarantined,
                    fresh_len: fresh.len(),
                    recovered,
                    elapsed,
                })
                .await?
            {
                Ok(gen_id) => Some(gen_id),
                Err(early) => return Ok(early),
            }
        } else {
            None
        };
        if fresh.is_empty() && recovered > 0 {
            self.record_recovered_only_batch(token, recovered).await?;
        }
        if cancel.is_cancelled() {
            self.release(token).await?;
            return Ok(StreamStageResult::Cancelled {
                durable_generation: durable,
            });
        }
        self.acknowledge_and_complete(token, source, &records, fresh.len(), recovered)
            .await
    }

    fn filter_fresh_records<'a, R>(
        &self,
        records: &'a [StreamStageRecord<R>],
    ) -> Vec<&'a StreamStageRecord<R>> {
        let stored = self
            .checkpoint()
            .positions()
            .iter()
            .map(|p| (&p.lane, p.offset))
            .collect::<BTreeMap<_, _>>();
        records
            .iter()
            .filter(|r| {
                stored
                    .get(&r.position.lane)
                    .is_none_or(|offset| r.position.offset > *offset)
            })
            .collect()
    }

    async fn receive_batch<T: StreamStageSource>(
        &mut self,
        token: Uuid,
        source: &mut T,
        cancel: &CancellationToken,
    ) -> Result<Result<Vec<StreamStageRecord<T::Receipt>>, StreamStageResult>, StreamStageError>
    {
        let records = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.release(token).await?;
                return Ok(Err(StreamStageResult::Cancelled { durable_generation: None }));
            }
            r = tokio::time::timeout(
                Duration::from_millis(self.config.receive_timeout_ms),
                source.receive(self.config.max_batch_records),
            ) => match r {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    self.release(token).await?;
                    return Err(e.into());
                }
                Err(_) => {
                    self.release(token).await?;
                    return Ok(Err(StreamStageResult::Idle));
                }
            }
        };
        if records.is_empty() {
            self.release(token).await?;
            return Ok(Err(StreamStageResult::Idle));
        }
        Ok(Ok(records))
    }

    async fn acknowledge_and_complete<T: StreamStageSource>(
        &mut self,
        token: Uuid,
        source: &mut T,
        records: &[StreamStageRecord<T::Receipt>],
        processed: usize,
        recovered: usize,
    ) -> Result<StreamStageResult, StreamStageError> {
        self.owned(token)?;
        let generation = self.checkpoint().generation();
        let ack = tokio::time::timeout(
            Duration::from_millis(self.config.source_timeout_ms),
            source.acknowledge(records),
        )
        .await
        .unwrap_or_else(|_| {
            Err(StreamStageSourceError::Retryable(
                "acknowledgement timeout; commit may have happened".into(),
            ))
        });
        if let Err(error) = ack {
            let _ = self.record_ack_failure(token).await;
            return Err(StreamStageError::Acknowledgement { generation, error });
        }
        self.release(token).await?;
        Ok(StreamStageResult::Completed {
            generation,
            processed,
            recovered,
        })
    }

    async fn decode_fresh_inputs<I: DeserializeOwned, R>(
        &mut self,
        token: Uuid,
        fresh: &[&StreamStageRecord<R>],
    ) -> Result<
        Result<(Vec<StreamStageInput<I>>, Vec<StreamQuarantinedInput>), StreamStageResult>,
        StreamStageError,
    > {
        let mut inputs = Vec::new();
        let mut quarantined = Vec::new();
        for r in fresh {
            let contract = self.config.input.contracts.get(&r.position.lane.source);
            if !self.validators.is_empty() && contract.is_none() {
                self.release(token).await?;
                return Err(StreamStageError::InvalidConfig(
                    "source has no pinned consume contract".into(),
                ));
            }
            let violation = self
                .validators
                .get(&r.position.lane.source)
                .and_then(|v| v.iter_errors(&r.message.payload).next())
                .map(|e| {
                    (
                        StreamInputFailure::SchemaViolation,
                        bounded_error(format!(
                            "consume schema violation at schema {}",
                            e.schema_path()
                        )),
                    )
                });
            let decoded = if let Some(failure) = violation {
                Err(failure)
            } else {
                serde_json::from_value(r.message.payload.clone()).map_err(|_| {
                    (
                        StreamInputFailure::TypedDecode,
                        "payload cannot be decoded into the processor input type".into(),
                    )
                })
            };
            match decoded {
                Ok(payload) => inputs.push(StreamStageInput {
                    position: r.position.clone(),
                    message: r.message.clone(),
                    payload,
                }),
                Err((failure, reason)) => {
                    if self.config.input.poison_policy == StreamPoisonPolicy::Halt {
                        self.begin_attempt(token, &r.position).await?;
                        return Ok(Err(self
                            .failed(token, StreamStageProcessError::Permanent(reason))
                            .await?));
                    }
                    quarantined.push(StreamQuarantinedInput {
                        id: Uuid::new_v4().to_string(),
                        position: r.position.clone(),
                        message: r.message.clone(),
                        failed_at: Utc::now(),
                        failure,
                        contract_sha256: contract.map(|c| c.sha256.clone()),
                        reason,
                    });
                }
            }
        }
        let mut retained = self.managed().quarantine.clone();
        retained.extend(quarantined.clone());
        if !quarantine_fits(&retained, &self.config.input)? {
            self.release(token).await?;
            return Ok(Err(StreamStageResult::Backpressured));
        }
        Ok(Ok((inputs, quarantined)))
    }

    async fn execute_processor_batch<I, P>(
        &mut self,
        token: Uuid,
        processor: &P,
        inputs: &[StreamStageInput<I>],
        cancel: &CancellationToken,
    ) -> Result<Result<(StreamStageTransition<S, O>, u64), StreamStageResult>, StreamStageError>
    where
        I: DeserializeOwned + Send + Sync,
        P: StreamStageProcessor<I, S, O>,
    {
        let started = tokio::time::Instant::now();
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.release(token).await?;
                return Ok(Err(StreamStageResult::Cancelled { durable_generation: None }));
            }
            r = tokio::time::timeout(
                Duration::from_millis(self.config.processing_timeout_ms),
                async {
                    if inputs.is_empty() {
                        Ok(StreamStageTransition {
                            state: self.checkpoint().state().clone(),
                            outputs: Vec::new(),
                        })
                    } else {
                        processor.process(self.checkpoint().state().clone(), inputs).await
                    }
                },
            ) => match r {
                Ok(r) => r,
                Err(_) => Err(StreamStageProcessError::Retryable("processing timeout".into())),
            }
        };
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let result = match result {
            Ok(r) => r,
            Err(e) => return Ok(Err(self.failed(token, e).await?)),
        };
        if result.outputs.len() > self.config.max_outputs_per_batch
            || serde_json::to_vec(&result.outputs)
                .map_err(StreamCheckpointError::from)?
                .len()
                > self.config.max_output_bytes
        {
            return Ok(Err(self
                .failed(
                    token,
                    StreamStageProcessError::Permanent("processor exceeded output bounds".into()),
                )
                .await?));
        }
        Ok(Ok((result, elapsed)))
    }

    async fn validate_source_positions<T: StreamStageSource>(
        &self,
        source: &mut T,
        records: &[StreamStageRecord<T::Receipt>],
    ) -> Result<Vec<StreamPosition>, StreamStageError> {
        let positions = tokio::time::timeout(
            Duration::from_millis(self.config.source_timeout_ms),
            source.validate(records),
        )
        .await
        .map_err(|_| StreamStageError::Timeout {
            operation: "validate",
        })??;
        if normalized(&positions)
            != normalized(
                &records
                    .iter()
                    .map(|r| r.position.clone())
                    .collect::<Vec<_>>(),
            )
        {
            return Err(StreamStageError::InvalidBatch(
                "validated positions do not match receipt batch".into(),
            ));
        }
        Ok(positions)
    }

    async fn commit_batch_checkpoint(
        &mut self,
        commit: BatchCheckpointCommit<'_, S, O>,
    ) -> Result<Result<u64, StreamStageResult>, StreamStageError> {
        let BatchCheckpointCommit {
            token,
            revision,
            transition: t,
            positions,
            quarantined,
            fresh_len,
            recovered,
            elapsed,
        } = commit;
        for attempt in 0..CAS_RETRIES {
            self.reload().await?;
            self.owned(token)?;
            if self.managed().revision != revision {
                return Err(StreamStageError::Fenced);
            }
            let mut next = self.coordinator.prepare_checkpoint(
                t.state.clone(),
                positions
                    .iter()
                    .filter(|p| {
                        self.checkpoint()
                            .positions()
                            .iter()
                            .find(|s| s.lane == p.lane)
                            .is_none_or(|s| p.offset >= s.offset)
                    })
                    .cloned(),
                t.outputs.clone(),
            )?;
            let m = next.processing.as_mut().unwrap();
            m.quarantine.extend(quarantined.iter().cloned());
            if !quarantine_fits(&m.quarantine, &self.config.input)? {
                self.release(token).await?;
                return Ok(Err(StreamStageResult::Backpressured));
            }
            m.counters.quarantined_records = m
                .counters
                .quarantined_records
                .saturating_add(u64::try_from(quarantined.len()).unwrap_or(u64::MAX));
            m.revision = m
                .revision
                .checked_add(1)
                .ok_or(StreamCheckpointError::GenerationOverflow)?;
            if fresh_len > 0 {
                m.retry = None;
            }
            m.counters.completed_batches = m.counters.completed_batches.saturating_add(1);
            m.counters.processed_records = m
                .counters
                .processed_records
                .saturating_add(u64::try_from(fresh_len).unwrap_or(u64::MAX));
            m.counters.recovered_records = m
                .counters
                .recovered_records
                .saturating_add(u64::try_from(recovered).unwrap_or(u64::MAX));
            m.counters.total_processing_ms = m.counters.total_processing_ms.saturating_add(elapsed);
            m.counters.last_processing_ms = elapsed;
            match self.persist(next).await {
                Err(StreamStageError::Checkpoint(StreamCheckpointError::Conflict { .. }))
                    if attempt + 1 < CAS_RETRIES =>
                {
                    continue;
                }
                r => r?,
            }
            return Ok(Ok(self.checkpoint().generation()));
        }
        Err(StreamStageError::Fenced)
    }

    async fn record_recovered_only_batch(
        &mut self,
        token: Uuid,
        recovered: usize,
    ) -> Result<(), StreamStageError> {
        for attempt in 0..CAS_RETRIES {
            self.reload().await?;
            self.owned(token)?;
            let mut next = self.coordinator.snapshot.clone();
            let m = next.processing.as_mut().unwrap();
            m.counters.recovered_records = m
                .counters
                .recovered_records
                .saturating_add(u64::try_from(recovered).unwrap_or(u64::MAX));
            match self.persist(next).await {
                Err(StreamStageError::Checkpoint(StreamCheckpointError::Conflict { .. }))
                    if attempt + 1 < CAS_RETRIES => {}
                r => {
                    r?;
                    break;
                }
            }
        }
        Ok(())
    }

    async fn record_ack_failure(&mut self, token: Uuid) -> Result<(), StreamStageError> {
        for _ in 0..CAS_RETRIES {
            self.reload().await?;
            self.owned(token)?;
            let mut next = self.coordinator.snapshot.clone();
            let m = next.processing.as_mut().unwrap();
            m.lease = None;
            m.counters.acknowledgement_failures =
                m.counters.acknowledgement_failures.saturating_add(1);
            match self.persist(next).await {
                Err(StreamStageError::Checkpoint(StreamCheckpointError::Conflict { .. })) => {}
                r => return r,
            }
        }
        Err(StreamStageError::Fenced)
    }
}
