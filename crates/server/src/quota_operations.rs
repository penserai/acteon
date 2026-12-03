//! Server facade for the shared, atomic quota persistence service.

pub(crate) use acteon_state::quotas::{
    QuotaMutationError, create, delete_canonical, load, policy_key, replace_observed, upsert,
};
