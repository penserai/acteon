//! Helpers for creating EC2 instance lifecycle actions.
use acteon_core::ActionRequest;
use std::collections::HashMap;

/// Create a builder for an EC2 `start_instances` action.
pub fn start_instances() -> Ec2StartBuilder {
    Ec2StartBuilder {
        instance_ids: Vec::new(),
        dedup_key: None,
    }
}

/// Builder for an EC2 `start_instances` action.
#[derive(Debug)]
pub struct Ec2StartBuilder {
    instance_ids: Vec<String>,
    dedup_key: Option<String>,
}

impl Ec2StartBuilder {
    /// Set the instance IDs to start.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = ids;
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `start_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `instance_ids` is empty.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.instance_ids.is_empty(),
            "EC2 instance_ids must not be empty"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "instance_ids".to_string(),
            serde_json::to_value(&self.instance_ids)
                .expect("Vec<String> serialization cannot fail"),
        );

        let mut action = ActionRequest::new(
            "aws-ec2",
            "start_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `stop_instances` action.
pub fn stop_instances() -> Ec2StopBuilder {
    Ec2StopBuilder {
        instance_ids: Vec::new(),
        hibernate: None,
        force: None,
        dedup_key: None,
    }
}

/// Builder for an EC2 `stop_instances` action.
#[derive(Debug)]
pub struct Ec2StopBuilder {
    instance_ids: Vec<String>,
    hibernate: Option<bool>,
    force: Option<bool>,
    dedup_key: Option<String>,
}

impl Ec2StopBuilder {
    /// Set the instance IDs to stop.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = ids;
        self
    }

    /// Whether to hibernate the instances instead of stopping them.
    #[must_use]
    pub fn hibernate(mut self, hibernate: bool) -> Self {
        self.hibernate = Some(hibernate);
        self
    }

    /// Whether to force the instances to stop without a graceful shutdown.
    #[must_use]
    pub fn force(mut self, force: bool) -> Self {
        self.force = Some(force);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `stop_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `instance_ids` is empty.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.instance_ids.is_empty(),
            "EC2 instance_ids must not be empty"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "instance_ids".to_string(),
            serde_json::to_value(&self.instance_ids)
                .expect("Vec<String> serialization cannot fail"),
        );

        if let Some(v) = self.hibernate {
            payload.insert("hibernate".to_string(), serde_json::Value::Bool(v));
        }
        if let Some(v) = self.force {
            payload.insert("force".to_string(), serde_json::Value::Bool(v));
        }

        let mut action = ActionRequest::new(
            "aws-ec2",
            "stop_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `reboot_instances` action.
pub fn reboot_instances() -> Ec2RebootBuilder {
    Ec2RebootBuilder {
        instance_ids: Vec::new(),
        dedup_key: None,
    }
}

/// Builder for an EC2 `reboot_instances` action.
#[derive(Debug)]
pub struct Ec2RebootBuilder {
    instance_ids: Vec<String>,
    dedup_key: Option<String>,
}

impl Ec2RebootBuilder {
    /// Set the instance IDs to reboot.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = ids;
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `reboot_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `instance_ids` is empty.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.instance_ids.is_empty(),
            "EC2 instance_ids must not be empty"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "instance_ids".to_string(),
            serde_json::to_value(&self.instance_ids)
                .expect("Vec<String> serialization cannot fail"),
        );

        let mut action = ActionRequest::new(
            "aws-ec2",
            "reboot_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `terminate_instances` action.
pub fn terminate_instances() -> Ec2TerminateBuilder {
    Ec2TerminateBuilder {
        instance_ids: Vec::new(),
        dedup_key: None,
    }
}

/// Builder for an EC2 `terminate_instances` action.
#[derive(Debug)]
pub struct Ec2TerminateBuilder {
    instance_ids: Vec<String>,
    dedup_key: Option<String>,
}

impl Ec2TerminateBuilder {
    /// Set the instance IDs to terminate.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = ids;
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `terminate_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `instance_ids` is empty.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.instance_ids.is_empty(),
            "EC2 instance_ids must not be empty"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "instance_ids".to_string(),
            serde_json::to_value(&self.instance_ids)
                .expect("Vec<String> serialization cannot fail"),
        );

        let mut action = ActionRequest::new(
            "aws-ec2",
            "terminate_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `hibernate_instances` action.
pub fn hibernate_instances() -> Ec2HibernateBuilder {
    Ec2HibernateBuilder {
        instance_ids: Vec::new(),
        dedup_key: None,
    }
}

/// Builder for an EC2 `hibernate_instances` action.
#[derive(Debug)]
pub struct Ec2HibernateBuilder {
    instance_ids: Vec<String>,
    dedup_key: Option<String>,
}

impl Ec2HibernateBuilder {
    /// Set the instance IDs to hibernate.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = ids;
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `hibernate_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `instance_ids` is empty.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.instance_ids.is_empty(),
            "EC2 instance_ids must not be empty"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "instance_ids".to_string(),
            serde_json::to_value(&self.instance_ids)
                .expect("Vec<String> serialization cannot fail"),
        );

        let mut action = ActionRequest::new(
            "aws-ec2",
            "hibernate_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `run_instances` action.
pub fn run_instances() -> Ec2RunBuilder {
    Ec2RunBuilder {
        image_id: String::new(),
        instance_type: String::new(),
        min_count: None,
        max_count: None,
        key_name: None,
        security_group_ids: None,
        subnet_id: None,
        user_data: None,
        tags: None,
        iam_instance_profile: None,
        dedup_key: None,
    }
}

/// Builder for an EC2 `run_instances` action.
#[derive(Debug)]
pub struct Ec2RunBuilder {
    image_id: String,
    instance_type: String,
    min_count: Option<i32>,
    max_count: Option<i32>,
    key_name: Option<String>,
    security_group_ids: Option<Vec<String>>,
    subnet_id: Option<String>,
    user_data: Option<String>,
    tags: Option<HashMap<String, String>>,
    iam_instance_profile: Option<String>,
    dedup_key: Option<String>,
}

impl Ec2RunBuilder {
    /// Set the AMI ID.
    #[must_use]
    pub fn image_id(mut self, image_id: impl Into<String>) -> Self {
        self.image_id = image_id.into();
        self
    }

    /// Set the instance type (e.g., `"t3.micro"`).
    #[must_use]
    pub fn instance_type(mut self, instance_type: impl Into<String>) -> Self {
        self.instance_type = instance_type.into();
        self
    }

    /// Set the minimum number of instances to launch.
    #[must_use]
    pub fn min_count(mut self, count: i32) -> Self {
        self.min_count = Some(count);
        self
    }

    /// Set the maximum number of instances to launch.
    #[must_use]
    pub fn max_count(mut self, count: i32) -> Self {
        self.max_count = Some(count);
        self
    }

    /// Set the key-pair name.
    #[must_use]
    pub fn key_name(mut self, key_name: impl Into<String>) -> Self {
        self.key_name = Some(key_name.into());
        self
    }

    /// Set the security group IDs.
    #[must_use]
    pub fn security_group_ids(mut self, ids: Vec<String>) -> Self {
        self.security_group_ids = Some(ids);
        self
    }

    /// Set the subnet ID.
    #[must_use]
    pub fn subnet_id(mut self, subnet_id: impl Into<String>) -> Self {
        self.subnet_id = Some(subnet_id.into());
        self
    }

    /// Set the base64-encoded user data script.
    #[must_use]
    pub fn user_data(mut self, user_data: impl Into<String>) -> Self {
        self.user_data = Some(user_data.into());
        self
    }

    /// Set tags to apply to the launched instances.
    #[must_use]
    pub fn tags(mut self, tags: HashMap<String, String>) -> Self {
        self.tags = Some(tags);
        self
    }

    /// Set the IAM instance profile name or ARN.
    #[must_use]
    pub fn iam_instance_profile(mut self, profile: impl Into<String>) -> Self {
        self.iam_instance_profile = Some(profile.into());
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `run_instances` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `image_id` or `instance_type` have not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.image_id.is_empty(),
            "EC2 image_id must be set for run_instances"
        );
        assert!(
            !self.instance_type.is_empty(),
            "EC2 instance_type must be set for run_instances"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "image_id".to_string(),
            serde_json::Value::String(self.image_id),
        );
        payload.insert(
            "instance_type".to_string(),
            serde_json::Value::String(self.instance_type),
        );

        if let Some(v) = self.min_count {
            payload.insert("min_count".to_string(), serde_json::Value::Number(v.into()));
        }
        if let Some(v) = self.max_count {
            payload.insert("max_count".to_string(), serde_json::Value::Number(v.into()));
        }
        if let Some(v) = self.key_name {
            payload.insert("key_name".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.security_group_ids {
            payload.insert(
                "security_group_ids".to_string(),
                serde_json::to_value(v).expect("Vec<String> serialization cannot fail"),
            );
        }
        if let Some(v) = self.subnet_id {
            payload.insert("subnet_id".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.user_data {
            payload.insert("user_data".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.tags {
            payload.insert(
                "tags".to_string(),
                serde_json::to_value(v).expect("HashMap<String, String> serialization cannot fail"),
            );
        }
        if let Some(v) = self.iam_instance_profile {
            payload.insert(
                "iam_instance_profile".to_string(),
                serde_json::Value::String(v),
            );
        }

        let mut action = ActionRequest::new(
            "aws-ec2",
            "run_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `attach_volume` action.
pub fn attach_volume() -> Ec2AttachVolumeBuilder {
    Ec2AttachVolumeBuilder {
        volume_id: String::new(),
        instance_id: String::new(),
        device: String::new(),
        dedup_key: None,
    }
}

/// Builder for an EC2 `attach_volume` action.
#[derive(Debug)]
pub struct Ec2AttachVolumeBuilder {
    volume_id: String,
    instance_id: String,
    device: String,
    dedup_key: Option<String>,
}

impl Ec2AttachVolumeBuilder {
    /// Set the EBS volume ID.
    #[must_use]
    pub fn volume_id(mut self, volume_id: impl Into<String>) -> Self {
        self.volume_id = volume_id.into();
        self
    }

    /// Set the EC2 instance ID to attach to.
    #[must_use]
    pub fn instance_id(mut self, instance_id: impl Into<String>) -> Self {
        self.instance_id = instance_id.into();
        self
    }

    /// Set the device name (e.g., `"/dev/sdf"`).
    #[must_use]
    pub fn device(mut self, device: impl Into<String>) -> Self {
        self.device = device.into();
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `attach_volume` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `volume_id`, `instance_id`, or `device` have not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.volume_id.is_empty(),
            "EC2 volume_id must be set for attach_volume"
        );
        assert!(
            !self.instance_id.is_empty(),
            "EC2 instance_id must be set for attach_volume"
        );
        assert!(
            !self.device.is_empty(),
            "EC2 device must be set for attach_volume"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "volume_id".to_string(),
            serde_json::Value::String(self.volume_id),
        );
        payload.insert(
            "instance_id".to_string(),
            serde_json::Value::String(self.instance_id),
        );
        payload.insert("device".to_string(), serde_json::Value::String(self.device));

        let mut action = ActionRequest::new(
            "aws-ec2",
            "attach_volume",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `detach_volume` action.
pub fn detach_volume() -> Ec2DetachVolumeBuilder {
    Ec2DetachVolumeBuilder {
        volume_id: String::new(),
        instance_id: None,
        device: None,
        force: None,
        dedup_key: None,
    }
}

/// Builder for an EC2 `detach_volume` action.
#[derive(Debug)]
pub struct Ec2DetachVolumeBuilder {
    volume_id: String,
    instance_id: Option<String>,
    device: Option<String>,
    force: Option<bool>,
    dedup_key: Option<String>,
}

impl Ec2DetachVolumeBuilder {
    /// Set the EBS volume ID.
    #[must_use]
    pub fn volume_id(mut self, volume_id: impl Into<String>) -> Self {
        self.volume_id = volume_id.into();
        self
    }

    /// Set the EC2 instance ID to detach from.
    #[must_use]
    pub fn instance_id(mut self, instance_id: impl Into<String>) -> Self {
        self.instance_id = Some(instance_id.into());
        self
    }

    /// Set the device name.
    #[must_use]
    pub fn device(mut self, device: impl Into<String>) -> Self {
        self.device = Some(device.into());
        self
    }

    /// Whether to force the detachment.
    #[must_use]
    pub fn force(mut self, force: bool) -> Self {
        self.force = Some(force);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `detach_volume` `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `volume_id` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.volume_id.is_empty(),
            "EC2 volume_id must be set for detach_volume"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "volume_id".to_string(),
            serde_json::Value::String(self.volume_id),
        );

        if let Some(v) = self.instance_id {
            payload.insert("instance_id".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.device {
            payload.insert("device".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.force {
            payload.insert("force".to_string(), serde_json::Value::Bool(v));
        }

        let mut action = ActionRequest::new(
            "aws-ec2",
            "detach_volume",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Create a builder for an EC2 `describe_instances` action.
pub fn describe_instances() -> Ec2DescribeBuilder {
    Ec2DescribeBuilder {
        instance_ids: None,
        dedup_key: None,
    }
}

/// Builder for an EC2 `describe_instances` action.
#[derive(Debug)]
pub struct Ec2DescribeBuilder {
    instance_ids: Option<Vec<String>>,
    dedup_key: Option<String>,
}

impl Ec2DescribeBuilder {
    /// Set the instance IDs to describe. If not set, describes all instances.
    #[must_use]
    pub fn instance_ids(mut self, ids: Vec<String>) -> Self {
        self.instance_ids = Some(ids);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the EC2 `describe_instances` `ActionRequest`.
    pub fn build(self) -> ActionRequest {
        let mut payload = serde_json::Map::new();

        if let Some(ids) = self.instance_ids {
            payload.insert(
                "instance_ids".to_string(),
                serde_json::to_value(ids).expect("Vec<String> serialization cannot fail"),
            );
        }

        let mut action = ActionRequest::new(
            "aws-ec2",
            "describe_instances",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
