use super::{
    AttemptRequest, AuthorityChange, AuthorityCoordinator, AuthorityStamp, BTreeSet,
    CONTROL_BYTE_RESERVE, CONTROL_RECORD_RESERVE, ChangeRecord, Clock, CoordinationError,
    CoordinatorSnapshot, EvaluatedFederationTrustPublication, FederatedAttempt,
    FederatedDelegationImport, FederationAttemptCheck, FederationImportRecord,
    FederationImportReference, FederationTrustIssuanceCeiling, FederationTrustRecord, RETRIES,
    ResourceRef, RootBudget, RootReservation, ScopePurpose, StartRegistration,
    authority_allowed_at_acceptance, digest_valid, envelope_digest, evaluate, matches_effect,
    valid_effects, valid_historical_acceptance, valid_limits, valid_text, valid_trust,
    validate_invocation_shape, verify_invocation_signature, verify_signature,
};

impl AuthorityCoordinator {
    pub(crate) fn valid_federation_history(&self, state: &CoordinatorSnapshot) -> bool {
        let mut reconstructed = std::collections::BTreeMap::new();
        let mut trust_history = std::collections::BTreeMap::new();
        let mut events: Vec<_> = state.changes.values().collect();
        events.sort_by_key(|event| event.generation);
        for event in &events {
            match &event.change {
                AuthorityChange::PublishFederationTrust { trust } => {
                    let previous = reconstructed.get(&trust.id);
                    if !valid_trust(trust)
                        || previous.is_some_and(|record: &FederationTrustRecord| record.revoked)
                        || previous.map_or(Some(1), |record| record.trust.revision.checked_add(1))
                            != Some(trust.revision)
                        || previous.is_some_and(|record| {
                            record.trust.foreign_domain != trust.foreign_domain
                                || record.trust.local_audience != trust.local_audience
                        })
                    {
                        return false;
                    }
                    reconstructed.insert(
                        trust.id.clone(),
                        FederationTrustRecord {
                            trust: trust.clone(),
                            revoked: false,
                        },
                    );
                    trust_history.insert((trust.id.clone(), trust.revision), trust.clone());
                }
                AuthorityChange::RevokeFederationTrust {
                    trust_id,
                    expected_revision,
                } => {
                    let Some(record) = reconstructed.get_mut(trust_id) else {
                        return false;
                    };
                    if record.revoked || record.trust.revision != *expected_revision {
                        return false;
                    }
                    record.revoked = true;
                }
                _ => {}
            }
        }
        reconstructed == state.federation_trusts
            && state.federation_trusts.iter().all(|(id, record)| {
                id == &record.trust.id
                    && record.trust.approved.iter().all(|shape| {
                        self.validate_resource_scope(&shape.agent_resource).is_ok()
                            && std::iter::once(&shape.ingress_effect)
                                .chain(&shape.effects)
                                .flat_map(|effect| &effect.resources)
                                .all(|resource| self.validate_resource_scope(resource).is_ok())
                    })
            })
            && state.federation_imports.iter().all(|(id, import)| {
                self.valid_federation_import(state, &events, &trust_history, id, import)
            })
    }

    fn valid_federation_import(
        &self,
        state: &CoordinatorSnapshot,
        events: &[&ChangeRecord],
        trust_history: &std::collections::BTreeMap<(String, u64), super::FederationTrust>,
        id: &str,
        import: &FederationImportRecord,
    ) -> bool {
        let Ok(envelope) = import.signed_envelope.envelope() else {
            return false;
        };
        let historical_trust = trust_history.get(&(import.trust_id.clone(), import.trust_revision));
        id == import.id
            && digest_valid(&import.envelope_digest, 32)
            && envelope_digest(&import.signed_envelope).ok().as_ref()
                == Some(&import.envelope_digest)
            && valid_text(&import.issuer_domain)
            && valid_text(&import.trust_id)
            && import.trust_revision > 0
            && import.issuer_epoch > 0
            && import.expires_at_ms > import.accepted_at_ms
            && import.authority.incarnation == state.incarnation
            && import.authority.generation <= state.generation
            && authority_allowed_at_acceptance(events, import)
            && self.validate_resource_scope(&import.agent_resource).is_ok()
            && valid_effects(std::slice::from_ref(&import.ingress_effect))
            && valid_effects(&import.effects)
            && valid_limits(&import.limits)
            && import.max_depth > 0
            && valid_text(&import.root_id)
            && state.roots.get(&import.root_id).is_some_and(|root| {
                root.owner_subject == import.target.id()
                    && root.limits == import.limits
                    && root.accepted_context.is_none()
            })
            && !state
                .budget_parents
                .values()
                .any(|parent| parent == &import.root_id)
            && historical_trust.is_some_and(|trust| {
                verify_signature(trust, &import.signed_envelope).is_ok()
                    && valid_historical_acceptance(
                        trust,
                        &envelope,
                        import.accepted_at_ms,
                        state.limits.max_active,
                    )
                    && envelope.id == import.id
                    && envelope.issuer_domain == import.issuer_domain
                    && envelope.issuer_epoch == import.issuer_epoch
                    && envelope.source == import.source
                    && envelope.target == import.target
                    && envelope.agent_resource == import.agent_resource
                    && envelope.binding_digest == import.binding_digest
                    && envelope.skill == import.skill
                    && envelope.ingress_effect == import.ingress_effect
                    && envelope.effects == import.effects
                    && envelope.limits == import.limits
                    && envelope.max_depth == import.max_depth
                    && import.root_id == format!("federation:{}", import.envelope_digest)
                    && envelope.expires_at_ms == import.expires_at_ms
            })
    }

    pub async fn publish_federation_trust(
        &self,
        request: EvaluatedFederationTrustPublication<'_>,
    ) -> Result<ChangeRecord, CoordinationError> {
        let EvaluatedFederationTrustPublication {
            change_id,
            trust,
            expected_revision,
            ceiling,
            evaluated_authority,
            reason,
            clock,
        } = request;
        if !valid_trust(&trust)
            || !ceiling.approved.contains(&trust)
            || expected_revision.checked_add(1) != Some(trust.revision)
        {
            return Err(CoordinationError::Restricted);
        }
        self.change_federation_trust(
            (change_id, reason),
            AuthorityChange::PublishFederationTrust { trust },
            expected_revision,
            ceiling,
            evaluated_authority,
            clock,
        )
        .await
    }

    /// Terminal local revocation. A new relationship requires a new trust ID;
    /// retained imports remain inspectable but cannot authorize future work.
    #[allow(clippy::too_many_arguments)]
    pub async fn revoke_federation_trust_evaluated(
        &self,
        change_id: &str,
        trust_id: &str,
        expected_revision: u64,
        ceiling: &FederationTrustIssuanceCeiling,
        evaluated_authority: &AuthorityStamp,
        reason: &str,
        clock: &dyn Clock,
    ) -> Result<ChangeRecord, CoordinationError> {
        self.change_federation_trust(
            (change_id, reason),
            AuthorityChange::RevokeFederationTrust {
                trust_id: trust_id.into(),
                expected_revision,
            },
            expected_revision,
            ceiling,
            evaluated_authority,
            clock,
        )
        .await
    }

    async fn change_federation_trust(
        &self,
        (change_id, reason): (&str, &str),
        change: AuthorityChange,
        expected_revision: u64,
        ceiling: &FederationTrustIssuanceCeiling,
        evaluated_authority: &AuthorityStamp,
        clock: &dyn Clock,
    ) -> Result<ChangeRecord, CoordinationError> {
        if !valid_text(change_id) || !valid_text(reason) || ceiling.validate().is_err() {
            return Err(CoordinationError::Restricted);
        }
        for _ in 0..RETRIES {
            let (mut state, version) = self.load().await?;
            let now_ms = clock.now().timestamp_millis();
            if state.purpose != ScopePurpose::Execution || state.stamp() != *evaluated_authority {
                return Err(CoordinationError::StaleAuthority);
            }
            if now_ms < ceiling.valid_from_ms
                || now_ms >= ceiling.deadline_ms
                || state.revoked_subjects.contains(ceiling.issuer.id())
            {
                return Err(CoordinationError::Restricted);
            }
            let (trust_id, proposed) = match &change {
                AuthorityChange::PublishFederationTrust { trust } => {
                    (trust.id.as_str(), Some(trust))
                }
                AuthorityChange::RevokeFederationTrust { trust_id, .. } => {
                    (trust_id.as_str(), None)
                }
                _ => unreachable!("private federation trust change"),
            };
            let current = state.federation_trusts.get(trust_id);
            if let Some(existing) = state.changes.get(change_id) {
                if existing.change != change
                    || existing.actor != ceiling.issuer.id()
                    || existing.reason != reason
                {
                    return Err(CoordinationError::Conflict);
                }
                return Ok(existing.clone());
            }
            if current.map_or(0, |record| record.trust.revision) != expected_revision
                || current.is_some_and(|record| record.revoked)
            {
                return Err(CoordinationError::Conflict);
            }
            self.validate_federation_trust_change(proposed, current, ceiling, now_ms)?;
            let reserve_records = if proposed.is_some() {
                CONTROL_RECORD_RESERVE
            } else {
                0
            };
            let reserve_bytes = if proposed.is_some() {
                CONTROL_BYTE_RESERVE
            } else {
                0
            };
            if state.record_count() >= state.limits.max_records - reserve_records {
                return Err(CoordinationError::Capacity);
            }
            match &change {
                AuthorityChange::PublishFederationTrust { trust } => {
                    state.federation_trusts.insert(
                        trust.id.clone(),
                        FederationTrustRecord {
                            trust: trust.clone(),
                            revoked: false,
                        },
                    );
                }
                AuthorityChange::RevokeFederationTrust {
                    trust_id,
                    expected_revision,
                } => Self::revoke_federation_trust(&mut state, trust_id, *expected_revision)?,
                _ => unreachable!("private federation trust change"),
            }
            state.generation = state
                .generation
                .checked_add(1)
                .ok_or(CoordinationError::Capacity)?;
            let record = ChangeRecord {
                change: change.clone(),
                actor: ceiling.issuer.id().into(),
                reason: reason.into(),
                generation: state.generation,
                pending: true,
            };
            state.changes.insert(change_id.into(), record.clone());
            if state.record_count() > state.limits.max_records - reserve_records
                || Self::encode(&state)?.len() > state.limits.max_bytes - reserve_bytes
            {
                return Err(CoordinationError::Capacity);
            }
            if self.commit(&state, version).await? {
                return Ok(record);
            }
        }
        Err(CoordinationError::Contention)
    }

    fn validate_federation_trust_change(
        &self,
        proposed: Option<&super::FederationTrust>,
        current: Option<&FederationTrustRecord>,
        ceiling: &FederationTrustIssuanceCeiling,
        now_ms: i64,
    ) -> Result<(), CoordinationError> {
        if let Some(trust) = proposed {
            if !ceiling.approved.contains(trust)
                || trust.deadline_ms <= now_ms
                || current.is_some_and(|record| {
                    record.trust.foreign_domain != trust.foreign_domain
                        || record.trust.local_audience != trust.local_audience
                })
                || trust.approved.iter().any(|shape| {
                    self.validate_resource_scope(&shape.agent_resource).is_err()
                        || std::iter::once(&shape.ingress_effect)
                            .chain(&shape.effects)
                            .flat_map(|effect| &effect.resources)
                            .any(|resource| self.validate_resource_scope(resource).is_err())
                })
            {
                return Err(CoordinationError::Restricted);
            }
        } else if !current.is_some_and(|record| ceiling.approved.contains(&record.trust)) {
            return Err(CoordinationError::Restricted);
        }
        Ok(())
    }

    /// Verify and durably import one assertion. Replay observes the same record;
    /// a reused ID with different signed bytes conflicts.
    pub async fn import_federated_delegation(
        &self,
        request: FederatedDelegationImport<'_>,
    ) -> Result<FederationImportRecord, CoordinationError> {
        let digest = envelope_digest(request.signed)?;
        let envelope = request.signed.envelope()?;
        for _ in 0..RETRIES {
            let (mut state, version) = self.load().await?;
            if state.stamp() != *request.expected_authority {
                return Err(CoordinationError::StaleAuthority);
            }
            if let Some(existing) = state.federation_imports.get(&envelope.id) {
                if existing.envelope_digest != digest {
                    return Err(CoordinationError::Conflict);
                }
                Self::check_federation_import_in_snapshot(
                    &state,
                    &FederationImportReference {
                        id: existing.id.clone(),
                        envelope_digest: existing.envelope_digest.clone(),
                    },
                    request.clock.now().timestamp_millis(),
                )?;
                return Ok(existing.clone());
            }
            if state.record_count() >= state.limits.max_records - CONTROL_RECORD_RESERVE {
                return Err(CoordinationError::Capacity);
            }
            let mut imported = evaluate(
                self,
                &state,
                request.signed,
                request.clock.now().timestamp_millis(),
            )?;
            if state.roots.contains_key(&imported.root_id)
                || state.budget_parents.contains_key(&imported.root_id)
            {
                return Err(CoordinationError::Conflict);
            }
            state.roots.insert(
                imported.root_id.clone(),
                RootBudget {
                    owner_subject: imported.target.id().into(),
                    accepted_context: None,
                    limits: imported.limits.clone(),
                    spent_units: 0,
                    active_attempts: 0,
                    cancelled: false,
                },
            );
            state.generation = state
                .generation
                .checked_add(1)
                .ok_or(CoordinationError::Capacity)?;
            imported.authority = state.stamp();
            state
                .federation_imports
                .insert(imported.id.clone(), imported.clone());
            if state.record_count() > state.limits.max_records - CONTROL_RECORD_RESERVE
                || Self::encode(&state)?.len() > state.limits.max_bytes - CONTROL_BYTE_RESERVE
            {
                return Err(CoordinationError::Capacity);
            }
            if self.commit(&state, version).await? {
                return Ok(imported);
            }
        }
        Err(CoordinationError::Contention)
    }

    pub(crate) fn check_federation_import_in_snapshot(
        state: &CoordinatorSnapshot,
        reference: &FederationImportReference,
        now_ms: i64,
    ) -> Result<FederationImportRecord, CoordinationError> {
        let imported = state
            .federation_imports
            .get(&reference.id)
            .filter(|record| record.envelope_digest == reference.envelope_digest)
            .ok_or(CoordinationError::Restricted)?;
        let trust = state
            .federation_trusts
            .get(&imported.trust_id)
            .filter(|record| {
                !record.revoked
                    && record.trust.revision == imported.trust_revision
                    && record.trust.foreign_domain == imported.issuer_domain
                    && imported.issuer_epoch >= record.trust.minimum_issuer_epoch
            })
            .ok_or(CoordinationError::Restricted)?;
        if now_ms < imported.accepted_at_ms
            || now_ms >= imported.expires_at_ms
            || now_ms >= trust.trust.deadline_ms
            || state.revoked_subjects.contains(imported.target.id())
            || std::iter::once(&imported.agent_resource)
                .chain(
                    std::iter::once(&imported.ingress_effect)
                        .chain(&imported.effects)
                        .flat_map(|effect| &effect.resources),
                )
                .any(|resource| state.closed_resources.contains(resource))
            || crate::registry::mutation_pending(state, &imported.agent_resource)
            || state
                .agent_registry
                .get(imported.agent_resource.id())
                .is_some_and(|record| {
                    let q = &record.qualification;
                    record.retired
                        || q.agent != imported.agent_resource
                        || q.target != imported.target
                        || q.bindings.get(&imported.skill) != Some(&imported.binding_digest)
                })
            || !state.roots.get(&imported.root_id).is_some_and(|root| {
                root.owner_subject == imported.target.id()
                    && root.limits == imported.limits
                    && root.accepted_context.is_none()
                    && !root.cancelled
            })
        {
            return Err(CoordinationError::Restricted);
        }
        Ok(imported.clone())
    }

    pub(crate) fn validate_federated_attempt_in_snapshot(
        state: &CoordinatorSnapshot,
        check: Option<&FederationAttemptCheck<'_>>,
        subject: &str,
        resources: &BTreeSet<ResourceRef>,
        reservation: Option<&RootReservation>,
    ) -> Result<(), CoordinationError> {
        let uses_federated_root = reservation.is_some_and(|reservation| {
            state
                .federation_imports
                .values()
                .any(|import| import.root_id == reservation.root_id)
        });
        let Some(check) = check else {
            return if uses_federated_root {
                Err(CoordinationError::Restricted)
            } else {
                Ok(())
            };
        };
        let invocation = check.invocation.invocation()?;
        validate_invocation_shape(&invocation)?;
        let imported = Self::check_federation_import_in_snapshot(
            state,
            &invocation.import,
            check.clock.now().timestamp_millis(),
        )?;
        let trust = state
            .federation_trusts
            .get(&imported.trust_id)
            .filter(|record| !record.revoked && record.trust.revision == imported.trust_revision)
            .ok_or(CoordinationError::Restricted)?;
        verify_invocation_signature(&trust.trust, check.invocation)?;
        let envelope = imported.signed_envelope.envelope()?;
        let now_ms = check.clock.now().timestamp_millis();
        if imported.target.id() != subject
            || invocation.issued_at_ms < envelope.issued_at_ms
            || invocation.issued_at_ms > now_ms.saturating_add(trust.trust.max_clock_skew_ms)
            || now_ms >= invocation.expires_at_ms
            || invocation.expires_at_ms > imported.expires_at_ms
            || invocation
                .expires_at_ms
                .saturating_sub(invocation.issued_at_ms)
                > trust.trust.max_revocation_staleness_ms
            || !imported
                .effects
                .iter()
                .any(|allowed| matches_effect(allowed, check.effect))
            || resources != &check.effect.resources.iter().cloned().collect()
            || reservation.is_none_or(|reservation| reservation.root_id != imported.root_id)
        {
            return Err(CoordinationError::Restricted);
        }
        Ok(())
    }

    /// Recheck current local trust and expiry immediately before deriving local
    /// execution authority. This read alone does not register an effect.
    pub async fn check_federation_import(
        &self,
        reference: &FederationImportReference,
        clock: &dyn Clock,
    ) -> Result<FederationImportRecord, CoordinationError> {
        if !valid_text(&reference.id) || !digest_valid(&reference.envelope_digest, 32) {
            return Err(CoordinationError::Invalid(
                "federation import reference".into(),
            ));
        }
        let state = self.snapshot().await?;
        Self::check_federation_import_in_snapshot(&state, reference, clock.now().timestamp_millis())
    }

    /// Verify a signed invocation and its exact local effect without spending
    /// budget or registering a delivery. This is a journal-admission preflight;
    /// callers must still use `register_federated_attempt` immediately before
    /// every external effect, where all checks run again in the start CAS.
    pub async fn check_federated_attempt(
        &self,
        request: FederatedAttempt<'_>,
    ) -> Result<FederationImportRecord, CoordinationError> {
        if request.units == 0 {
            return Err(CoordinationError::Invalid("federated attempt units".into()));
        }
        let invocation = request.invocation.invocation()?;
        validate_invocation_shape(&invocation)?;
        let state = self.snapshot().await?;
        if state.stamp() != *request.expected_authority {
            return Err(CoordinationError::StaleAuthority);
        }
        let imported = state
            .federation_imports
            .get(&invocation.import.id)
            .filter(|record| record.envelope_digest == invocation.import.envelope_digest)
            .ok_or(CoordinationError::Restricted)?;
        Self::validate_federated_attempt_in_snapshot(
            &state,
            Some(&FederationAttemptCheck {
                invocation: request.invocation,
                effect: request.effect,
                clock: request.clock,
            }),
            imported.target.id(),
            &request.effect.resources.iter().cloned().collect(),
            Some(&RootReservation {
                root_id: imported.root_id.clone(),
                units: request.units,
            }),
        )?;
        Ok(imported.clone())
    }

    /// Register an imported effect with current trust, exact attenuation and
    /// root accounting checked inside the same CAS as the effect start.
    pub async fn register_federated_attempt(
        &self,
        request: FederatedAttempt<'_>,
    ) -> Result<StartRegistration, CoordinationError> {
        self.register_federated_attempt_inner(request, None).await
    }

    /// Register the same exact federated attempt while sealing the trusted
    /// host's immutable operation journal into the coordinator start record.
    pub async fn register_federated_attempt_with_operation(
        &self,
        request: FederatedAttempt<'_>,
        operation: &crate::AttemptEvidenceReference,
    ) -> Result<StartRegistration, CoordinationError> {
        self.register_federated_attempt_inner(request, Some(operation))
            .await
    }

    async fn register_federated_attempt_inner(
        &self,
        request: FederatedAttempt<'_>,
        operation: Option<&crate::AttemptEvidenceReference>,
    ) -> Result<StartRegistration, CoordinationError> {
        if request.units == 0 {
            return Err(CoordinationError::Invalid("federated attempt units".into()));
        }
        let invocation = request.invocation.invocation()?;
        validate_invocation_shape(&invocation)?;
        let attempt_id = request.invocation.attempt_id(request.ordinal)?;
        let snapshot = self.snapshot().await?;
        let imported = snapshot
            .federation_imports
            .get(&invocation.import.id)
            .filter(|record| record.envelope_digest == invocation.import.envelope_digest)
            .ok_or(CoordinationError::Restricted)?;
        self.register_attempt_checked(
            AttemptRequest {
                id: &attempt_id,
                subject: imported.target.id(),
                resources: &request.effect.resources,
                request_digest: request.request_digest,
                expected_authority: request.expected_authority,
                reservation: Some(RootReservation {
                    root_id: imported.root_id.clone(),
                    units: request.units,
                }),
                now_ms: request.clock.now().timestamp_millis(),
            },
            None,
            operation,
            Some(&FederationAttemptCheck {
                invocation: request.invocation,
                effect: request.effect,
                clock: request.clock,
            }),
        )
        .await
    }

    pub(crate) fn revoke_federation_trust(
        state: &mut CoordinatorSnapshot,
        trust_id: &str,
        expected_revision: u64,
    ) -> Result<(), CoordinationError> {
        let record = state
            .federation_trusts
            .get_mut(trust_id)
            .ok_or(CoordinationError::Conflict)?;
        if record.trust.revision != expected_revision {
            return Err(CoordinationError::Conflict);
        }
        record.revoked = true;
        Ok(())
    }
}
