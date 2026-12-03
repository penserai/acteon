//! Canonical route registration and operation metadata.
//!
//! `routes.json` is the reviewed source. The build script validates it and
//! generates both Axum registration and this runtime inventory, so registration,
//! permission ceilings, streaming classification, and SDK catalogs cannot drift.

use crate::auth::role::Permission;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseKind {
    Json,
    Text,
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyLimit {
    Default,
    A2a,
}

#[derive(Debug)]
pub struct RouteDeclaration {
    pub name: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub permission: Option<Permission>,
    pub public: bool,
    pub response: ResponseKind,
    pub body_limit: BodyLimit,
}

include!(concat!(env!("OUT_DIR"), "/routes_generated.rs"));
