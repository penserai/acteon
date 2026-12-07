"""Data models for the Acteon client."""

from dataclasses import dataclass
from typing import Any

# =============================================================================
# Payload Template Types
# =============================================================================


@dataclass
class TemplateInfo:
    """A payload template."""

    id: str
    name: str
    namespace: str
    tenant: str
    content: str
    created_at: str
    updated_at: str
    description: str | None = None
    labels: dict[str, str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TemplateInfo":
        return cls(
            id=data["id"],
            name=data["name"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            content=data["content"],
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            description=data.get("description"),
            labels=data.get("labels"),
        )


@dataclass
class CreateTemplateRequest:
    """Request to create a payload template."""

    name: str

    content: str
    description: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {"name": self.name, "content": self.content}
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class UpdateTemplateRequest:
    """Request to update a payload template."""

    content: str | None = None
    description: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {}
        if self.content is not None:
            result["content"] = self.content
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class ListTemplatesResponse:
    """Response from listing templates."""

    templates: list[TemplateInfo]
    count: int
    next_cursor: str | None = None
    examined: int = 0
    index_migration: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListTemplatesResponse":
        return cls(
            templates=[TemplateInfo.from_dict(t) for t in data["templates"]],
            count=data["count"],
            next_cursor=data.get("next_cursor"),
            examined=data.get("examined", 0),
            index_migration=data.get("index_migration", False),
        )


@dataclass
class TemplateProfileField:
    """A field in a template profile.

    Either an inline string value or a reference to a template via ``$ref``.
    """

    value: str | None = None
    ref: str | None = None

    def to_dict(self) -> Any:
        if self.ref is not None:
            return {"$ref": self.ref}
        return self.value

    @classmethod
    def from_dict(cls, data: Any) -> "TemplateProfileField":
        if isinstance(data, str):
            return cls(value=data)
        if isinstance(data, dict) and "$ref" in data:
            return cls(ref=data["$ref"])
        return cls(value=str(data))


@dataclass
class TemplateProfileInfo:
    """A template profile that groups multiple templates."""

    id: str
    name: str
    namespace: str
    tenant: str
    fields: dict[str, TemplateProfileField]
    created_at: str
    updated_at: str
    description: str | None = None
    labels: dict[str, str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TemplateProfileInfo":
        raw_fields = data.get("fields", {})
        fields = {k: TemplateProfileField.from_dict(v) for k, v in raw_fields.items()}
        return cls(
            id=data["id"],
            name=data["name"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            fields=fields,
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            description=data.get("description"),
            labels=data.get("labels"),
        )


@dataclass
class CreateProfileRequest:
    """Request to create a template profile."""

    name: str

    fields: dict[str, TemplateProfileField]
    description: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "name": self.name,
            "fields": {k: v.to_dict() for k, v in self.fields.items()},
        }
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class UpdateProfileRequest:
    """Request to update a template profile."""

    fields: dict[str, TemplateProfileField] | None = None
    description: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {}
        if self.fields is not None:
            result["fields"] = {k: v.to_dict() for k, v in self.fields.items()}
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class ListProfilesResponse:
    """Response from listing template profiles."""

    profiles: list[TemplateProfileInfo]
    count: int
    next_cursor: str | None = None
    examined: int = 0
    index_migration: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListProfilesResponse":
        return cls(
            profiles=[TemplateProfileInfo.from_dict(p) for p in data["profiles"]],
            count=data["count"],
            next_cursor=data.get("next_cursor"),
            examined=data.get("examined", 0),
            index_migration=data.get("index_migration", False),
        )


@dataclass
class RenderPreviewRequest:
    """Request to render a template profile with payload data."""

    profile: str

    payload: dict[str, Any]

    def to_dict(self) -> dict[str, Any]:
        return {"profile": self.profile, "payload": self.payload}


@dataclass
class RenderPreviewResponse:
    """Response from rendering a template profile."""

    rendered: dict[str, str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RenderPreviewResponse":
        return cls(rendered=data.get("rendered", {}))


def discord_message_payload(
    *,
    content: str | None = None,
    embeds: list[dict[str, Any]] | None = None,
    username: str | None = None,
    avatar_url: str | None = None,
    tts: bool | None = None,
) -> dict[str, Any]:
    """Build a payload for the Discord webhook provider.

    At least one of ``content`` or ``embeds`` must be provided.

    Args:
        content: Plain-text message content.
        embeds: List of Discord embed objects.
        username: Override the webhook's default username.
        avatar_url: Override the webhook's default avatar.
        tts: Whether the message should be read aloud.

    Returns:
        Payload dictionary suitable for an Action targeting the Discord provider.
    """
    payload: dict[str, Any] = {}
    if content is not None:
        payload["content"] = content
    if embeds is not None:
        payload["embeds"] = embeds
    if username is not None:
        payload["username"] = username
    if avatar_url is not None:
        payload["avatar_url"] = avatar_url
    if tts is not None:
        payload["tts"] = tts
    return payload


# =============================================================================
# AWS Provider Payload Helpers
# =============================================================================


def sns_publish_payload(
    message: str,
    *,
    subject: str | None = None,
    topic_arn: str | None = None,
    message_group_id: str | None = None,
    message_dedup_id: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS SNS provider.

    Args:
        message: Message body to publish.
        subject: Subject for email-protocol subscriptions.
        topic_arn: Override the topic ARN configured on the provider.
        message_group_id: Message group ID (for FIFO topics).
        message_dedup_id: Message deduplication ID (for FIFO topics).

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-sns`` provider.
    """
    payload: dict[str, Any] = {"message": message}
    if subject is not None:
        payload["subject"] = subject
    if topic_arn is not None:
        payload["topic_arn"] = topic_arn
    if message_group_id is not None:
        payload["message_group_id"] = message_group_id
    if message_dedup_id is not None:
        payload["message_dedup_id"] = message_dedup_id
    return payload


def lambda_invoke_payload(
    payload_data: Any = None,
    *,
    function_name: str | None = None,
    invocation_type: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS Lambda provider.

    Args:
        payload_data: JSON-serializable data to pass to the Lambda function.
        function_name: Override the function name configured on the provider.
        invocation_type: ``"RequestResponse"``, ``"Event"``, or ``"DryRun"``.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-lambda`` provider.
    """
    payload: dict[str, Any] = {}
    if payload_data is not None:
        payload["payload"] = payload_data
    if function_name is not None:
        payload["function_name"] = function_name
    if invocation_type is not None:
        payload["invocation_type"] = invocation_type
    return payload


def eventbridge_put_event_payload(
    source: str,
    detail_type: str,
    detail: Any,
    *,
    event_bus_name: str | None = None,
    resources: list[str] | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS ``EventBridge`` provider.

    Args:
        source: Event source (e.g., ``"com.myapp.orders"``).
        detail_type: Event detail type (e.g., ``"OrderCreated"``).
        detail: Event detail as a JSON-serializable value.
        event_bus_name: Override the event bus name configured on the provider.
        resources: List of resource ARNs associated with the event.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-eventbridge`` provider.
    """
    payload: dict[str, Any] = {
        "source": source,
        "detail_type": detail_type,
        "detail": detail,
    }
    if event_bus_name is not None:
        payload["event_bus_name"] = event_bus_name
    if resources is not None:
        payload["resources"] = resources
    return payload


def sqs_send_message_payload(
    message_body: str,
    *,
    queue_url: str | None = None,
    delay_seconds: int | None = None,
    message_group_id: str | None = None,
    message_dedup_id: str | None = None,
    message_attributes: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS SQS provider.

    Args:
        message_body: Message body text.
        queue_url: Override the queue URL configured on the provider.
        delay_seconds: Delivery delay in seconds (0-900).
        message_group_id: Message group ID (for FIFO queues).
        message_dedup_id: Message deduplication ID (for FIFO queues).
        message_attributes: Message attributes as key-value pairs.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-sqs`` provider.
    """
    payload: dict[str, Any] = {"message_body": message_body}
    if queue_url is not None:
        payload["queue_url"] = queue_url
    if delay_seconds is not None:
        payload["delay_seconds"] = delay_seconds
    if message_group_id is not None:
        payload["message_group_id"] = message_group_id
    if message_dedup_id is not None:
        payload["message_dedup_id"] = message_dedup_id
    if message_attributes is not None:
        payload["message_attributes"] = message_attributes
    return payload


def s3_put_object_payload(
    key: str,
    *,
    bucket: str | None = None,
    body: str | None = None,
    body_base64: str | None = None,
    content_type: str | None = None,
    metadata: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS S3 put-object action.

    Args:
        key: S3 object key.
        bucket: Override the bucket name configured on the provider.
        body: Object body as a UTF-8 string.
        body_base64: Object body as base64-encoded bytes.
        content_type: Content type (e.g., ``"application/json"``).
        metadata: Object metadata as key-value pairs.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-s3`` provider
        with action type ``put_object``.
    """
    payload: dict[str, Any] = {"key": key}
    if bucket is not None:
        payload["bucket"] = bucket
    if body is not None:
        payload["body"] = body
    if body_base64 is not None:
        payload["body_base64"] = body_base64
    if content_type is not None:
        payload["content_type"] = content_type
    if metadata is not None:
        payload["metadata"] = metadata
    return payload


def s3_get_object_payload(
    key: str,
    *,
    bucket: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS S3 get-object action.

    Args:
        key: S3 object key.
        bucket: Override the bucket name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-s3`` provider
        with action type ``get_object``.
    """
    payload: dict[str, Any] = {"key": key}
    if bucket is not None:
        payload["bucket"] = bucket
    return payload


def s3_delete_object_payload(
    key: str,
    *,
    bucket: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS S3 delete-object action.

    Args:
        key: S3 object key.
        bucket: Override the bucket name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-s3`` provider
        with action type ``delete_object``.
    """
    payload: dict[str, Any] = {"key": key}
    if bucket is not None:
        payload["bucket"] = bucket
    return payload


# =============================================================================
# AWS EC2 Provider Payload Helpers
# =============================================================================


def ec2_start_instances_payload(
    instance_ids: list[str],
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 start-instances action.

    Args:
        instance_ids: List of EC2 instance IDs to start.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``start_instances``.
    """
    return {"instance_ids": instance_ids}


def ec2_stop_instances_payload(
    instance_ids: list[str],
    *,
    hibernate: bool | None = None,
    force: bool | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 stop-instances action.

    Args:
        instance_ids: List of EC2 instance IDs to stop.
        hibernate: Whether to hibernate the instances instead of stopping.
        force: Whether to force stop the instances.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``stop_instances``.
    """
    payload: dict[str, Any] = {"instance_ids": instance_ids}
    if hibernate is not None:
        payload["hibernate"] = hibernate
    if force is not None:
        payload["force"] = force
    return payload


def ec2_reboot_instances_payload(
    instance_ids: list[str],
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 reboot-instances action.

    Args:
        instance_ids: List of EC2 instance IDs to reboot.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``reboot_instances``.
    """
    return {"instance_ids": instance_ids}


def ec2_terminate_instances_payload(
    instance_ids: list[str],
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 terminate-instances action.

    Args:
        instance_ids: List of EC2 instance IDs to terminate.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``terminate_instances``.
    """
    return {"instance_ids": instance_ids}


def ec2_hibernate_instances_payload(
    instance_ids: list[str],
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 hibernate-instances action.

    Args:
        instance_ids: List of EC2 instance IDs to hibernate.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``hibernate_instances``.
    """
    return {"instance_ids": instance_ids}


def ec2_run_instances_payload(
    image_id: str,
    instance_type: str,
    *,
    min_count: int | None = None,
    max_count: int | None = None,
    key_name: str | None = None,
    security_group_ids: list[str] | None = None,
    subnet_id: str | None = None,
    user_data: str | None = None,
    tags: dict[str, str] | None = None,
    iam_instance_profile: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 run-instances action.

    Args:
        image_id: AMI ID to launch.
        instance_type: EC2 instance type (e.g., ``"t3.micro"``).
        min_count: Minimum number of instances to launch.
        max_count: Maximum number of instances to launch.
        key_name: Name of the key pair for SSH access.
        security_group_ids: List of security group IDs.
        subnet_id: VPC subnet ID to launch into.
        user_data: Base64-encoded user data script.
        tags: Tags to apply to the launched instances.
        iam_instance_profile: IAM instance profile name or ARN.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``run_instances``.
    """
    payload: dict[str, Any] = {
        "image_id": image_id,
        "instance_type": instance_type,
    }
    if min_count is not None:
        payload["min_count"] = min_count
    if max_count is not None:
        payload["max_count"] = max_count
    if key_name is not None:
        payload["key_name"] = key_name
    if security_group_ids is not None:
        payload["security_group_ids"] = security_group_ids
    if subnet_id is not None:
        payload["subnet_id"] = subnet_id
    if user_data is not None:
        payload["user_data"] = user_data
    if tags is not None:
        payload["tags"] = tags
    if iam_instance_profile is not None:
        payload["iam_instance_profile"] = iam_instance_profile
    return payload


def ec2_attach_volume_payload(
    volume_id: str,
    instance_id: str,
    device: str,
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 attach-volume action.

    Args:
        volume_id: EBS volume ID to attach.
        instance_id: EC2 instance ID to attach the volume to.
        device: Device name (e.g., ``"/dev/sdf"``).

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``attach_volume``.
    """
    return {
        "volume_id": volume_id,
        "instance_id": instance_id,
        "device": device,
    }


def ec2_detach_volume_payload(
    volume_id: str,
    *,
    instance_id: str | None = None,
    device: str | None = None,
    force: bool | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 detach-volume action.

    Args:
        volume_id: EBS volume ID to detach.
        instance_id: EC2 instance ID to detach the volume from.
        device: Device name.
        force: Whether to force detach the volume.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``detach_volume``.
    """
    payload: dict[str, Any] = {"volume_id": volume_id}
    if instance_id is not None:
        payload["instance_id"] = instance_id
    if device is not None:
        payload["device"] = device
    if force is not None:
        payload["force"] = force
    return payload


def ec2_describe_instances_payload(
    *,
    instance_ids: list[str] | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS EC2 describe-instances action.

    Args:
        instance_ids: Optional list of EC2 instance IDs to describe.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-ec2`` provider
        with action type ``describe_instances``.
    """
    payload: dict[str, Any] = {}
    if instance_ids is not None:
        payload["instance_ids"] = instance_ids
    return payload


# =============================================================================
# AWS Auto Scaling Provider Payload Helpers
# =============================================================================


def autoscaling_describe_groups_payload(
    *,
    group_names: list[str] | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS Auto Scaling describe-groups action.

    Args:
        group_names: Optional list of Auto Scaling group names to describe.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-autoscaling``
        provider with action type ``describe_auto_scaling_groups``.
    """
    payload: dict[str, Any] = {}
    if group_names is not None:
        payload["auto_scaling_group_names"] = group_names
    return payload


def autoscaling_set_desired_capacity_payload(
    group_name: str,
    desired_capacity: int,
    *,
    honor_cooldown: bool | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS Auto Scaling set-desired-capacity action.

    Args:
        group_name: Auto Scaling group name.
        desired_capacity: Desired number of instances.
        honor_cooldown: Whether to honor the cooldown period.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-autoscaling``
        provider with action type ``set_desired_capacity``.
    """
    payload: dict[str, Any] = {
        "auto_scaling_group_name": group_name,
        "desired_capacity": desired_capacity,
    }
    if honor_cooldown is not None:
        payload["honor_cooldown"] = honor_cooldown
    return payload


def autoscaling_update_group_payload(
    group_name: str,
    *,
    min_size: int | None = None,
    max_size: int | None = None,
    desired_capacity: int | None = None,
    default_cooldown: int | None = None,
    health_check_type: str | None = None,
    health_check_grace_period: int | None = None,
) -> dict[str, Any]:
    """Build a payload for the AWS Auto Scaling update-group action.

    Args:
        group_name: Auto Scaling group name.
        min_size: Minimum group size.
        max_size: Maximum group size.
        desired_capacity: Desired number of instances.
        default_cooldown: Default cooldown period in seconds.
        health_check_type: Health check type (e.g., ``"EC2"``, ``"ELB"``).
        health_check_grace_period: Health check grace period in seconds.

    Returns:
        Payload dictionary suitable for an Action targeting the ``aws-autoscaling``
        provider with action type ``update_auto_scaling_group``.
    """
    payload: dict[str, Any] = {
        "auto_scaling_group_name": group_name,
    }
    if min_size is not None:
        payload["min_size"] = min_size
    if max_size is not None:
        payload["max_size"] = max_size
    if desired_capacity is not None:
        payload["desired_capacity"] = desired_capacity
    if default_cooldown is not None:
        payload["default_cooldown"] = default_cooldown
    if health_check_type is not None:
        payload["health_check_type"] = health_check_type
    if health_check_grace_period is not None:
        payload["health_check_grace_period"] = health_check_grace_period
    return payload


# =============================================================================
# Azure Blob Storage Provider Payload Helpers
# =============================================================================


def azure_blob_upload_payload(
    blob_name: str,
    *,
    container: str | None = None,
    body: str | None = None,
    body_base64: str | None = None,
    content_type: str | None = None,
    metadata: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a payload for an Azure Blob Storage upload action.

    Args:
        blob_name: Name of the blob to upload.
        container: Override the container name configured on the provider.
        body: Blob body as a UTF-8 string.
        body_base64: Blob body as base64-encoded bytes.
        content_type: Content type (e.g., ``"application/json"``).
        metadata: Blob metadata as key-value pairs.

    Returns:
        Payload dictionary suitable for an Action targeting the ``azure-blob``
        provider with action type ``upload_blob``.
    """
    payload: dict[str, Any] = {"blob_name": blob_name}
    if container is not None:
        payload["container"] = container
    if body is not None:
        payload["body"] = body
    if body_base64 is not None:
        payload["body_base64"] = body_base64
    if content_type is not None:
        payload["content_type"] = content_type
    if metadata is not None:
        payload["metadata"] = metadata
    return payload


def azure_blob_download_payload(
    blob_name: str,
    *,
    container: str | None = None,
) -> dict[str, Any]:
    """Build a payload for an Azure Blob Storage download action.

    Args:
        blob_name: Name of the blob to download.
        container: Override the container name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``azure-blob``
        provider with action type ``download_blob``.
    """
    payload: dict[str, Any] = {"blob_name": blob_name}
    if container is not None:
        payload["container"] = container
    return payload


def azure_blob_delete_payload(
    blob_name: str,
    *,
    container: str | None = None,
) -> dict[str, Any]:
    """Build a payload for an Azure Blob Storage delete action.

    Args:
        blob_name: Name of the blob to delete.
        container: Override the container name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``azure-blob``
        provider with action type ``delete_blob``.
    """
    payload: dict[str, Any] = {"blob_name": blob_name}
    if container is not None:
        payload["container"] = container
    return payload


# =============================================================================
# Azure Event Hubs Provider Payload Helpers
# =============================================================================


def azure_eventhubs_send_payload(
    body: Any,
    *,
    event_hub_name: str | None = None,
    partition_id: str | None = None,
    properties: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a payload for an Azure Event Hubs send action.

    Args:
        body: Event body as a JSON-serializable value.
        event_hub_name: Override the Event Hub name configured on the provider.
        partition_id: Target a specific partition.
        properties: Application properties as key-value pairs.

    Returns:
        Payload dictionary suitable for an Action targeting the ``azure-eventhubs``
        provider with action type ``send_event``.
    """
    payload: dict[str, Any] = {"body": body}
    if event_hub_name is not None:
        payload["event_hub_name"] = event_hub_name
    if partition_id is not None:
        payload["partition_id"] = partition_id
    if properties is not None:
        payload["properties"] = properties
    return payload


def azure_eventhubs_send_batch_payload(
    events: list[dict[str, Any]],
    *,
    event_hub_name: str | None = None,
) -> dict[str, Any]:
    """Build a payload for an Azure Event Hubs send-batch action.

    Args:
        events: List of event objects to send as a batch.
        event_hub_name: Override the Event Hub name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``azure-eventhubs``
        provider with action type ``send_batch``.
    """
    payload: dict[str, Any] = {"events": events}
    if event_hub_name is not None:
        payload["event_hub_name"] = event_hub_name
    return payload


# =============================================================================
# GCP Pub/Sub Provider Payload Helpers
# =============================================================================


def gcp_pubsub_publish_payload(
    data: str,
    *,
    data_base64: str | None = None,
    attributes: dict[str, str] | None = None,
    ordering_key: str | None = None,
    topic: str | None = None,
) -> dict[str, Any]:
    """Build a payload for a GCP Pub/Sub publish action.

    Args:
        data: Message data as a UTF-8 string.
        data_base64: Message data as base64-encoded bytes.
        attributes: Message attributes as key-value pairs.
        ordering_key: Ordering key for ordered delivery.
        topic: Override the topic configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``gcp-pubsub``
        provider with action type ``publish``.
    """
    payload: dict[str, Any] = {"data": data}
    if data_base64 is not None:
        payload["data_base64"] = data_base64
    if attributes is not None:
        payload["attributes"] = attributes
    if ordering_key is not None:
        payload["ordering_key"] = ordering_key
    if topic is not None:
        payload["topic"] = topic
    return payload


def gcp_pubsub_publish_batch_payload(
    messages: list[dict[str, Any]],
    *,
    topic: str | None = None,
) -> dict[str, Any]:
    """Build a payload for a GCP Pub/Sub publish-batch action.

    Args:
        messages: List of message objects to publish as a batch.
        topic: Override the topic configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``gcp-pubsub``
        provider with action type ``publish_batch``.
    """
    payload: dict[str, Any] = {"messages": messages}
    if topic is not None:
        payload["topic"] = topic
    return payload


# =============================================================================
# GCP Cloud Storage Provider Payload Helpers
# =============================================================================


def gcp_storage_upload_payload(
    object_name: str,
    *,
    bucket: str | None = None,
    body: str | None = None,
    body_base64: str | None = None,
    content_type: str | None = None,
    metadata: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a payload for a GCP Cloud Storage upload action.

    Args:
        object_name: Name of the object to upload.
        bucket: Override the bucket name configured on the provider.
        body: Object body as a UTF-8 string.
        body_base64: Object body as base64-encoded bytes.
        content_type: Content type (e.g., ``"application/json"``).
        metadata: Object metadata as key-value pairs.

    Returns:
        Payload dictionary suitable for an Action targeting the ``gcp-storage``
        provider with action type ``upload_object``.
    """
    payload: dict[str, Any] = {"object_name": object_name}
    if bucket is not None:
        payload["bucket"] = bucket
    if body is not None:
        payload["body"] = body
    if body_base64 is not None:
        payload["body_base64"] = body_base64
    if content_type is not None:
        payload["content_type"] = content_type
    if metadata is not None:
        payload["metadata"] = metadata
    return payload


def gcp_storage_download_payload(
    object_name: str,
    *,
    bucket: str | None = None,
) -> dict[str, Any]:
    """Build a payload for a GCP Cloud Storage download action.

    Args:
        object_name: Name of the object to download.
        bucket: Override the bucket name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``gcp-storage``
        provider with action type ``download_object``.
    """
    payload: dict[str, Any] = {"object_name": object_name}
    if bucket is not None:
        payload["bucket"] = bucket
    return payload


def gcp_storage_delete_payload(
    object_name: str,
    *,
    bucket: str | None = None,
) -> dict[str, Any]:
    """Build a payload for a GCP Cloud Storage delete action.

    Args:
        object_name: Name of the object to delete.
        bucket: Override the bucket name configured on the provider.

    Returns:
        Payload dictionary suitable for an Action targeting the ``gcp-storage``
        provider with action type ``delete_object``.
    """
    payload: dict[str, Any] = {"object_name": object_name}
    if bucket is not None:
        payload["bucket"] = bucket
    return payload


@dataclass
class CoverageKey:
    """A unique combination of coverage dimensions."""

    namespace: str
    tenant: str
    provider: str
    action_type: str


@dataclass
class CoverageEntry:
    """Per-combination coverage statistics."""

    key: CoverageKey
    total: int
    covered: int
    uncovered: int
    matched_rules: list[str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "CoverageEntry":
        return cls(
            key=CoverageKey(
                namespace=data["namespace"],
                tenant=data["tenant"],
                provider=data["provider"],
                action_type=data["action_type"],
            ),
            total=data["total"],
            covered=data["covered"],
            uncovered=data["uncovered"],
            matched_rules=data.get("matched_rules", []),
        )


@dataclass
class CoverageQuery:
    """Options for a rule coverage analysis."""

    from_time: str | None = None  # RFC 3339 timestamp
    to_time: str | None = None  # RFC 3339 timestamp


@dataclass
class CoverageReport:
    """Full rule coverage report."""

    scanned_from: str  # RFC 3339 timestamp
    scanned_to: str  # RFC 3339 timestamp
    total_actions: int
    unique_combinations: int
    fully_covered: int
    partially_covered: int
    uncovered: int
    rules_loaded: int
    entries: list[CoverageEntry]
    unmatched_rules: list[str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "CoverageReport":
        return cls(
            scanned_from=data["scanned_from"],
            scanned_to=data["scanned_to"],
            total_actions=data["total_actions"],
            unique_combinations=data["unique_combinations"],
            fully_covered=data["fully_covered"],
            partially_covered=data["partially_covered"],
            uncovered=data["uncovered"],
            rules_loaded=data["rules_loaded"],
            entries=[CoverageEntry.from_dict(e) for e in data.get("entries", [])],
            unmatched_rules=data.get("unmatched_rules", []),
        )


@dataclass
class SigningKeyEntry:
    """One verifying key entry in the server's active signing keyring.

    Mirrors the response shape of
    ``GET /.well-known/acteon-signing-keys``.
    """

    signer_id: str
    kid: str
    algorithm: str
    public_key: str  # base64-encoded raw 32-byte Ed25519 public key
    tenants: list[str]
    namespaces: list[str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SigningKeyEntry":
        return cls(
            signer_id=data["signer_id"],
            kid=data["kid"],
            algorithm=data["algorithm"],
            public_key=data["public_key"],
            tenants=list(data.get("tenants", [])),
            namespaces=list(data.get("namespaces", [])),
        )


@dataclass
class SigningKeysResponse:
    """Response body from the JWKS-style signing key discovery endpoint.

    ``keys`` is empty when signing is disabled on the server. The
    server also returns a ``count`` field we preserve as a
    convenience, but it is always equal to ``len(keys)``.
    """

    keys: list[SigningKeyEntry]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SigningKeysResponse":
        keys = [SigningKeyEntry.from_dict(k) for k in data.get("keys", [])]
        return cls(keys=keys, count=int(data.get("count", len(keys))))


# ----------------------------------------------------------------------
# Swarm runs
# ----------------------------------------------------------------------


@dataclass
class SwarmRunSnapshot:
    """Snapshot of a single long-running swarm goal tracked by the server."""

    run_id: str
    plan_id: str
    objective: str
    status: str
    started_at: str
    namespace: str
    tenant: str
    finished_at: str | None = None
    metrics: dict[str, Any] | None = None
    error: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SwarmRunSnapshot":
        return cls(
            run_id=data["run_id"],
            plan_id=data["plan_id"],
            objective=data["objective"],
            status=data["status"],
            started_at=data["started_at"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            finished_at=data.get("finished_at"),
            metrics=data.get("metrics"),
            error=data.get("error"),
        )


@dataclass
class SwarmRunFilter:
    """Query parameters for listing swarm runs."""

    status: str | None = None
    limit: int | None = None
    offset: int | None = None

    def to_params(self) -> dict[str, Any]:
        params: dict[str, Any] = {}

        if self.status is not None:
            params["status"] = self.status
        if self.limit is not None:
            params["limit"] = self.limit
        if self.offset is not None:
            params["offset"] = self.offset
        return params


@dataclass
class ListSwarmRunsResponse:
    """Response from listing swarm runs."""

    runs: list[SwarmRunSnapshot]
    total: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListSwarmRunsResponse":
        return cls(
            runs=[SwarmRunSnapshot.from_dict(r) for r in data.get("runs", [])],
            total=int(data.get("total", 0)),
        )


@dataclass
class PrincipalIdentity:
    """Stable actor metadata; kind does not grant authority."""

    id: str
    kind: str


@dataclass(frozen=True)
class TenantContext:
    """Exact namespace and tenant provisioned for this credential."""

    namespace: str
    tenant: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TenantContext":
        namespace, tenant = data["namespace"], data["tenant"]
        if (
            not isinstance(namespace, str)
            or not namespace
            or not isinstance(tenant, str)
            or not tenant
        ):
            raise ValueError("invalid authenticated tenant context")
        return cls(namespace, tenant)


@dataclass
class CredentialIdentity:
    """Current credential and its optional operator-configured actor binding."""

    credential_id: str
    auth_method: str
    role: str
    scope: TenantContext
    principal: PrincipalIdentity | None = None
    authority_id: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "CredentialIdentity":
        actor = data.get("principal")
        return cls(
            data["credential_id"],
            data["auth_method"],
            data["role"],
            TenantContext.from_dict(data["scope"]),
            None if actor is None else PrincipalIdentity(actor["id"], actor["kind"]),
            data.get("authority_id"),
        )
