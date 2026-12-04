//! Local definitions override matching durable observations and survive refresh.
//! Removing a local definition reveals the durable value, if one exists.

use super::TemplateCatalog;
use std::collections::HashMap;

pub(crate) trait ConfigurationValue: Clone + Default {
    fn overlay(&mut self, local: &Self);
}

impl ConfigurationValue for TemplateCatalog {
    fn overlay(&mut self, local: &Self) {
        for (scope, templates) in &local.templates {
            self.templates
                .entry(scope.clone())
                .or_default()
                .extend(templates.clone());
        }
        for (scope, profiles) in &local.profiles {
            self.profiles
                .entry(scope.clone())
                .or_default()
                .extend(profiles.clone());
        }
    }
}

impl ConfigurationValue for HashMap<String, Vec<crate::silence_enforcement::CachedSilence>> {
    fn overlay(&mut self, local: &Self) {
        for (namespace, silences) in local {
            let bucket = self.entry(namespace.clone()).or_default();
            for silence in silences {
                bucket.retain(|old| {
                    old.silence.tenant != silence.silence.tenant
                        || old.silence.id != silence.silence.id
                });
                bucket.push(silence.clone());
            }
        }
    }
}

impl ConfigurationValue for HashMap<String, Vec<acteon_core::TimeInterval>> {
    fn overlay(&mut self, local: &Self) {
        for (namespace, intervals) in local {
            let bucket = self.entry(namespace.clone()).or_default();
            for interval in intervals {
                bucket.retain(|old| old.tenant != interval.tenant || old.name != interval.name);
                bucket.push(interval.clone());
            }
        }
    }
}

#[cfg(test)]
impl ConfigurationValue for Option<i32> {
    fn overlay(&mut self, local: &Self) {
        if local.is_some() {
            *self = *local;
        }
    }
}
