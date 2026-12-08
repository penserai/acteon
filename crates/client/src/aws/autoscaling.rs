//! Helpers for creating Auto Scaling Group actions.
use acteon_core::ActionRequest;

/// Create a builder for an Auto Scaling `describe_auto_scaling_groups` action.
pub fn describe_groups() -> AsgDescribeBuilder {
    AsgDescribeBuilder {
        group_names: None,
        dedup_key: None,
    }
}

/// Builder for an Auto Scaling `describe_auto_scaling_groups` action.
#[derive(Debug)]
pub struct AsgDescribeBuilder {
    group_names: Option<Vec<String>>,
    dedup_key: Option<String>,
}

impl AsgDescribeBuilder {
    /// Set the Auto Scaling Group names to describe.
    #[must_use]
    pub fn group_names(mut self, names: Vec<String>) -> Self {
        self.group_names = Some(names);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the Auto Scaling `describe_auto_scaling_groups` `ActionRequest`.
    pub fn build(self) -> ActionRequest {
        let mut payload = serde_json::Map::new();

        if let Some(names) = self.group_names {
            payload.insert(
                "auto_scaling_group_names".to_string(),
                serde_json::to_value(names).expect("Vec<String> serialization cannot fail"),
            );
        }

        let mut action = ActionRequest::new(
            "aws-autoscaling",
            "describe_auto_scaling_groups",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an Auto Scaling `set_desired_capacity` action.
pub fn set_desired_capacity() -> AsgSetCapacityBuilder {
    AsgSetCapacityBuilder {
        group_name: String::new(),
        desired_capacity: 0,
        honor_cooldown: None,
        dedup_key: None,
    }
}

/// Builder for an Auto Scaling `set_desired_capacity` action.
#[derive(Debug)]
pub struct AsgSetCapacityBuilder {
    group_name: String,
    desired_capacity: i32,
    honor_cooldown: Option<bool>,
    dedup_key: Option<String>,
}

impl AsgSetCapacityBuilder {
    /// Set the Auto Scaling Group name.
    #[must_use]
    pub fn group_name(mut self, name: impl Into<String>) -> Self {
        self.group_name = name.into();
        self
    }

    /// Set the desired capacity.
    #[must_use]
    pub fn desired_capacity(mut self, capacity: i32) -> Self {
        self.desired_capacity = capacity;
        self
    }

    /// Whether to honor the group's cooldown period.
    #[must_use]
    pub fn honor_cooldown(mut self, honor: bool) -> Self {
        self.honor_cooldown = Some(honor);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the Auto Scaling `set_desired_capacity` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `group_name` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.group_name.is_empty(),
            "Auto Scaling group_name must be set"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "auto_scaling_group_name".to_string(),
            serde_json::Value::String(self.group_name),
        );
        payload.insert(
            "desired_capacity".to_string(),
            serde_json::Value::Number(self.desired_capacity.into()),
        );

        if let Some(v) = self.honor_cooldown {
            payload.insert("honor_cooldown".to_string(), serde_json::Value::Bool(v));
        }

        let mut action = ActionRequest::new(
            "aws-autoscaling",
            "set_desired_capacity",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an Auto Scaling `update_auto_scaling_group` action.
pub fn update_group() -> AsgUpdateBuilder {
    AsgUpdateBuilder {
        group_name: String::new(),
        min_size: None,
        max_size: None,
        desired_capacity: None,
        default_cooldown: None,
        health_check_type: None,
        health_check_grace_period: None,
        dedup_key: None,
    }
}

/// Builder for an Auto Scaling `update_auto_scaling_group` action.
#[derive(Debug)]
pub struct AsgUpdateBuilder {
    group_name: String,
    min_size: Option<i32>,
    max_size: Option<i32>,
    desired_capacity: Option<i32>,
    default_cooldown: Option<i32>,
    health_check_type: Option<String>,
    health_check_grace_period: Option<i32>,
    dedup_key: Option<String>,
}

impl AsgUpdateBuilder {
    /// Set the Auto Scaling Group name.
    #[must_use]
    pub fn group_name(mut self, name: impl Into<String>) -> Self {
        self.group_name = name.into();
        self
    }

    /// Set the new minimum size.
    #[must_use]
    pub fn min_size(mut self, size: i32) -> Self {
        self.min_size = Some(size);
        self
    }

    /// Set the new maximum size.
    #[must_use]
    pub fn max_size(mut self, size: i32) -> Self {
        self.max_size = Some(size);
        self
    }

    /// Set the new desired capacity.
    #[must_use]
    pub fn desired_capacity(mut self, capacity: i32) -> Self {
        self.desired_capacity = Some(capacity);
        self
    }

    /// Set the new default cooldown period in seconds.
    #[must_use]
    pub fn default_cooldown(mut self, cooldown: i32) -> Self {
        self.default_cooldown = Some(cooldown);
        self
    }

    /// Set the new health check type (`"EC2"` or `"ELB"`).
    #[must_use]
    pub fn health_check_type(mut self, hct: impl Into<String>) -> Self {
        self.health_check_type = Some(hct.into());
        self
    }

    /// Set the new health check grace period in seconds.
    #[must_use]
    pub fn health_check_grace_period(mut self, grace: i32) -> Self {
        self.health_check_grace_period = Some(grace);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the Auto Scaling `update_auto_scaling_group` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `group_name` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.group_name.is_empty(),
            "Auto Scaling group_name must be set"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "auto_scaling_group_name".to_string(),
            serde_json::Value::String(self.group_name),
        );

        if let Some(v) = self.min_size {
            payload.insert("min_size".to_string(), serde_json::Value::Number(v.into()));
        }
        if let Some(v) = self.max_size {
            payload.insert("max_size".to_string(), serde_json::Value::Number(v.into()));
        }
        if let Some(v) = self.desired_capacity {
            payload.insert(
                "desired_capacity".to_string(),
                serde_json::Value::Number(v.into()),
            );
        }
        if let Some(v) = self.default_cooldown {
            payload.insert(
                "default_cooldown".to_string(),
                serde_json::Value::Number(v.into()),
            );
        }
        if let Some(v) = self.health_check_type {
            payload.insert(
                "health_check_type".to_string(),
                serde_json::Value::String(v),
            );
        }
        if let Some(v) = self.health_check_grace_period {
            payload.insert(
                "health_check_grace_period".to_string(),
                serde_json::Value::Number(v.into()),
            );
        }

        let mut action = ActionRequest::new(
            "aws-autoscaling",
            "update_auto_scaling_group",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
