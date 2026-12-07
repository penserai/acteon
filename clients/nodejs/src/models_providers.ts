import { createAction, type Action } from "./models_core.js";


// =============================================================================
// Provider Payload Helpers
// =============================================================================

/** Payload for the Twilio SMS provider. */
export interface TwilioSmsPayload {
  to: string;
  body: string;
  from?: string;
  media_url?: string;
}

/** Create a payload for the Twilio SMS provider. */
export function createTwilioSmsPayload(
  to: string,
  body: string,
  options?: { from?: string; mediaUrl?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { to, body };
  if (options?.from) payload.from = options.from;
  if (options?.mediaUrl) payload.media_url = options.mediaUrl;
  return payload;
}

/** Payload for the Microsoft Teams provider. */
export interface TeamsMessagePayload {
  text?: string;
  title?: string;
  theme_color?: string;
  summary?: string;
  adaptive_card?: Record<string, unknown>;
}

/** Create a payload for the Teams provider (MessageCard). */
export function createTeamsMessagePayload(
  text: string,
  options?: { title?: string; themeColor?: string; summary?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { text };
  if (options?.title) payload.title = options.title;
  if (options?.themeColor) payload.theme_color = options.themeColor;
  if (options?.summary) payload.summary = options.summary;
  return payload;
}

/** Create a payload for the Teams provider (Adaptive Card). */
export function createTeamsAdaptiveCardPayload(
  card: Record<string, unknown>
): Record<string, unknown> {
  return { adaptive_card: card };
}

/** Payload for the Discord webhook provider. */
export interface DiscordMessagePayload {
  content?: string;
  embeds?: DiscordEmbed[];
  username?: string;
  avatar_url?: string;
  tts?: boolean;
}

/** A Discord embed object. */
export interface DiscordEmbed {
  title?: string;
  description?: string;
  color?: number;
  fields?: Array<{ name: string; value: string; inline?: boolean }>;
  footer?: { text: string };
  timestamp?: string;
}

/** Create a payload for the Discord webhook provider. */
export function createDiscordMessagePayload(
  options: {
    content?: string;
    embeds?: DiscordEmbed[];
    username?: string;
    avatarUrl?: string;
    tts?: boolean;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {};
  if (options.content !== undefined) payload.content = options.content;
  if (options.embeds !== undefined) payload.embeds = options.embeds;
  if (options.username !== undefined) payload.username = options.username;
  if (options.avatarUrl !== undefined) payload.avatar_url = options.avatarUrl;
  if (options.tts !== undefined) payload.tts = options.tts;
  return payload;
}

// =============================================================================
// AWS Provider Payload Helpers
// =============================================================================

/** Payload for the AWS SNS publish action. */
export interface SnsPublishPayload {
  message: string;
  subject?: string;
  topic_arn?: string;
  message_group_id?: string;
  message_dedup_id?: string;
}

/** Create a payload for the AWS SNS provider. */
export function createSnsPublishPayload(
  message: string,
  options?: {
    subject?: string;
    topicArn?: string;
    messageGroupId?: string;
    messageDedupId?: string;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { message };
  if (options?.subject) payload.subject = options.subject;
  if (options?.topicArn) payload.topic_arn = options.topicArn;
  if (options?.messageGroupId)
    payload.message_group_id = options.messageGroupId;
  if (options?.messageDedupId)
    payload.message_dedup_id = options.messageDedupId;
  return payload;
}

/** Payload for the AWS Lambda invoke action. */
export interface LambdaInvokePayload {
  payload?: unknown;
  function_name?: string;
  invocation_type?: "RequestResponse" | "Event" | "DryRun";
}

/** Create a payload for the AWS Lambda provider. */
export function createLambdaInvokePayload(
  payloadData?: unknown,
  options?: {
    functionName?: string;
    invocationType?: "RequestResponse" | "Event" | "DryRun";
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {};
  if (payloadData !== undefined) payload.payload = payloadData;
  if (options?.functionName) payload.function_name = options.functionName;
  if (options?.invocationType)
    payload.invocation_type = options.invocationType;
  return payload;
}

/** Payload for the AWS EventBridge put-event action. */
export interface EventBridgePutEventPayload {
  source: string;
  detail_type: string;
  detail: unknown;
  event_bus_name?: string;
  resources?: string[];
}

/** Create a payload for the AWS EventBridge provider. */
export function createEventBridgePutEventPayload(
  source: string,
  detailType: string,
  detail: unknown,
  options?: { eventBusName?: string; resources?: string[] }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    source,
    detail_type: detailType,
    detail,
  };
  if (options?.eventBusName) payload.event_bus_name = options.eventBusName;
  if (options?.resources) payload.resources = options.resources;
  return payload;
}

/** Payload for the AWS SQS send-message action. */
export interface SqsSendMessagePayload {
  message_body: string;
  queue_url?: string;
  delay_seconds?: number;
  message_group_id?: string;
  message_dedup_id?: string;
  message_attributes?: Record<string, string>;
}

/** Create a payload for the AWS SQS provider. */
export function createSqsSendMessagePayload(
  messageBody: string,
  options?: {
    queueUrl?: string;
    delaySeconds?: number;
    messageGroupId?: string;
    messageDedupId?: string;
    messageAttributes?: Record<string, string>;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { message_body: messageBody };
  if (options?.queueUrl) payload.queue_url = options.queueUrl;
  if (options?.delaySeconds !== undefined)
    payload.delay_seconds = options.delaySeconds;
  if (options?.messageGroupId)
    payload.message_group_id = options.messageGroupId;
  if (options?.messageDedupId)
    payload.message_dedup_id = options.messageDedupId;
  if (options?.messageAttributes)
    payload.message_attributes = options.messageAttributes;
  return payload;
}

/** Payload for the AWS S3 put-object action. */
export interface S3PutObjectPayload {
  key: string;
  bucket?: string;
  body?: string;
  body_base64?: string;
  content_type?: string;
  metadata?: Record<string, string>;
}

/** Create a payload for the AWS S3 put-object action. */
export function createS3PutObjectPayload(
  key: string,
  options?: {
    bucket?: string;
    body?: string;
    bodyBase64?: string;
    contentType?: string;
    metadata?: Record<string, string>;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { key };
  if (options?.bucket) payload.bucket = options.bucket;
  if (options?.body !== undefined) payload.body = options.body;
  if (options?.bodyBase64) payload.body_base64 = options.bodyBase64;
  if (options?.contentType) payload.content_type = options.contentType;
  if (options?.metadata) payload.metadata = options.metadata;
  return payload;
}

/** Payload for the AWS S3 get-object action. */
export interface S3GetObjectPayload {
  key: string;
  bucket?: string;
}

/** Create a payload for the AWS S3 get-object action. */
export function createS3GetObjectPayload(
  key: string,
  options?: { bucket?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { key };
  if (options?.bucket) payload.bucket = options.bucket;
  return payload;
}

/** Payload for the AWS S3 delete-object action. */
export interface S3DeleteObjectPayload {
  key: string;
  bucket?: string;
}

/** Create a payload for the AWS S3 delete-object action. */
export function createS3DeleteObjectPayload(
  key: string,
  options?: { bucket?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { key };
  if (options?.bucket) payload.bucket = options.bucket;
  return payload;
}

// =============================================================================
// AWS EC2 Provider Payload Helpers
// =============================================================================

/** Payload for the AWS EC2 start-instances action. */
export interface Ec2StartInstancesPayload {
  instance_ids: string[];
}

/** Create a payload for the AWS EC2 start-instances action. */
export function createEc2StartInstancesPayload(
  instanceIds: string[]
): Record<string, unknown> {
  return { instance_ids: instanceIds };
}

/** Payload for the AWS EC2 stop-instances action. */
export interface Ec2StopInstancesPayload {
  instance_ids: string[];
  hibernate?: boolean;
  force?: boolean;
}

/** Create a payload for the AWS EC2 stop-instances action. */
export function createEc2StopInstancesPayload(
  instanceIds: string[],
  options?: { hibernate?: boolean; force?: boolean }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { instance_ids: instanceIds };
  if (options?.hibernate !== undefined) payload.hibernate = options.hibernate;
  if (options?.force !== undefined) payload.force = options.force;
  return payload;
}

/** Payload for the AWS EC2 reboot-instances action. */
export interface Ec2RebootInstancesPayload {
  instance_ids: string[];
}

/** Create a payload for the AWS EC2 reboot-instances action. */
export function createEc2RebootInstancesPayload(
  instanceIds: string[]
): Record<string, unknown> {
  return { instance_ids: instanceIds };
}

/** Payload for the AWS EC2 terminate-instances action. */
export interface Ec2TerminateInstancesPayload {
  instance_ids: string[];
}

/** Create a payload for the AWS EC2 terminate-instances action. */
export function createEc2TerminateInstancesPayload(
  instanceIds: string[]
): Record<string, unknown> {
  return { instance_ids: instanceIds };
}

/** Create a payload for the AWS EC2 hibernate-instances action. */
export function createEc2HibernateInstancesPayload(
  instanceIds: string[]
): Record<string, unknown> {
  return { instance_ids: instanceIds };
}

/** Payload for the AWS EC2 run-instances action. */
export interface Ec2RunInstancesPayload {
  image_id: string;
  instance_type: string;
  min_count?: number;
  max_count?: number;
  key_name?: string;
  security_group_ids?: string[];
  subnet_id?: string;
  user_data?: string;
  tags?: Record<string, string>;
  iam_instance_profile?: string;
}

/** Create a payload for the AWS EC2 run-instances action. */
export function createEc2RunInstancesPayload(
  imageId: string,
  instanceType: string,
  options?: {
    minCount?: number;
    maxCount?: number;
    keyName?: string;
    securityGroupIds?: string[];
    subnetId?: string;
    userData?: string;
    tags?: Record<string, string>;
    iamInstanceProfile?: string;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    image_id: imageId,
    instance_type: instanceType,
  };
  if (options?.minCount !== undefined) payload.min_count = options.minCount;
  if (options?.maxCount !== undefined) payload.max_count = options.maxCount;
  if (options?.keyName !== undefined) payload.key_name = options.keyName;
  if (options?.securityGroupIds !== undefined)
    payload.security_group_ids = options.securityGroupIds;
  if (options?.subnetId !== undefined) payload.subnet_id = options.subnetId;
  if (options?.userData !== undefined) payload.user_data = options.userData;
  if (options?.tags !== undefined) payload.tags = options.tags;
  if (options?.iamInstanceProfile !== undefined)
    payload.iam_instance_profile = options.iamInstanceProfile;
  return payload;
}

/** Payload for the AWS EC2 attach-volume action. */
export interface Ec2AttachVolumePayload {
  volume_id: string;
  instance_id: string;
  device: string;
}

/** Create a payload for the AWS EC2 attach-volume action. */
export function createEc2AttachVolumePayload(
  volumeId: string,
  instanceId: string,
  device: string
): Record<string, unknown> {
  return {
    volume_id: volumeId,
    instance_id: instanceId,
    device,
  };
}

/** Payload for the AWS EC2 detach-volume action. */
export interface Ec2DetachVolumePayload {
  volume_id: string;
  instance_id?: string;
  device?: string;
  force?: boolean;
}

/** Create a payload for the AWS EC2 detach-volume action. */
export function createEc2DetachVolumePayload(
  volumeId: string,
  options?: { instanceId?: string; device?: string; force?: boolean }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { volume_id: volumeId };
  if (options?.instanceId !== undefined)
    payload.instance_id = options.instanceId;
  if (options?.device !== undefined) payload.device = options.device;
  if (options?.force !== undefined) payload.force = options.force;
  return payload;
}

/** Payload for the AWS EC2 describe-instances action. */
export interface Ec2DescribeInstancesPayload {
  instance_ids?: string[];
}

/** Create a payload for the AWS EC2 describe-instances action. */
export function createEc2DescribeInstancesPayload(
  options?: { instanceIds?: string[] }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {};
  if (options?.instanceIds !== undefined)
    payload.instance_ids = options.instanceIds;
  return payload;
}

// =============================================================================
// AWS Auto Scaling Provider Payload Helpers
// =============================================================================

/** Payload for the AWS Auto Scaling describe-groups action. */
export interface AsgDescribeGroupsPayload {
  auto_scaling_group_names?: string[];
}

/** Create a payload for the AWS Auto Scaling describe-groups action. */
export function createAsgDescribeGroupsPayload(
  options?: { groupNames?: string[] }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {};
  if (options?.groupNames !== undefined)
    payload.auto_scaling_group_names = options.groupNames;
  return payload;
}

/** Payload for the AWS Auto Scaling set-desired-capacity action. */
export interface AsgSetDesiredCapacityPayload {
  auto_scaling_group_name: string;
  desired_capacity: number;
  honor_cooldown?: boolean;
}

/** Create a payload for the AWS Auto Scaling set-desired-capacity action. */
export function createAsgSetDesiredCapacityPayload(
  groupName: string,
  desiredCapacity: number,
  options?: { honorCooldown?: boolean }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    auto_scaling_group_name: groupName,
    desired_capacity: desiredCapacity,
  };
  if (options?.honorCooldown !== undefined)
    payload.honor_cooldown = options.honorCooldown;
  return payload;
}

/** Payload for the AWS Auto Scaling update-group action. */
export interface AsgUpdateGroupPayload {
  auto_scaling_group_name: string;
  min_size?: number;
  max_size?: number;
  desired_capacity?: number;
  default_cooldown?: number;
  health_check_type?: string;
  health_check_grace_period?: number;
}

/** Create a payload for the AWS Auto Scaling update-group action. */
export function createAsgUpdateGroupPayload(
  groupName: string,
  options?: {
    minSize?: number;
    maxSize?: number;
    desiredCapacity?: number;
    defaultCooldown?: number;
    healthCheckType?: string;
    healthCheckGracePeriod?: number;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    auto_scaling_group_name: groupName,
  };
  if (options?.minSize !== undefined) payload.min_size = options.minSize;
  if (options?.maxSize !== undefined) payload.max_size = options.maxSize;
  if (options?.desiredCapacity !== undefined)
    payload.desired_capacity = options.desiredCapacity;
  if (options?.defaultCooldown !== undefined)
    payload.default_cooldown = options.defaultCooldown;
  if (options?.healthCheckType !== undefined)
    payload.health_check_type = options.healthCheckType;
  if (options?.healthCheckGracePeriod !== undefined)
    payload.health_check_grace_period = options.healthCheckGracePeriod;
  return payload;
}

// =============================================================================
// Azure Blob Storage Provider Payload Helpers
// =============================================================================

/** Payload for the Azure Blob Storage upload-blob action. */
export interface AzureBlobUploadPayload {
  blob_name: string;
  container?: string;
  body?: string;
  body_base64?: string;
  content_type?: string;
  metadata?: Record<string, string>;
}

/** Create a payload for the Azure Blob Storage upload-blob action. */
export function createAzureBlobUploadPayload(
  blobName: string,
  options?: {
    container?: string;
    body?: string;
    bodyBase64?: string;
    contentType?: string;
    metadata?: Record<string, string>;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { blob_name: blobName };
  if (options?.container) payload.container = options.container;
  if (options?.body !== undefined) payload.body = options.body;
  if (options?.bodyBase64) payload.body_base64 = options.bodyBase64;
  if (options?.contentType) payload.content_type = options.contentType;
  if (options?.metadata) payload.metadata = options.metadata;
  return payload;
}

/** Payload for the Azure Blob Storage download-blob action. */
export interface AzureBlobDownloadPayload {
  blob_name: string;
  container?: string;
}

/** Create a payload for the Azure Blob Storage download-blob action. */
export function createAzureBlobDownloadPayload(
  blobName: string,
  options?: { container?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { blob_name: blobName };
  if (options?.container) payload.container = options.container;
  return payload;
}

/** Payload for the Azure Blob Storage delete-blob action. */
export interface AzureBlobDeletePayload {
  blob_name: string;
  container?: string;
}

/** Create a payload for the Azure Blob Storage delete-blob action. */
export function createAzureBlobDeletePayload(
  blobName: string,
  options?: { container?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { blob_name: blobName };
  if (options?.container) payload.container = options.container;
  return payload;
}

// =============================================================================
// Azure Event Hubs Provider Payload Helpers
// =============================================================================

/** Payload for the Azure Event Hubs send-event action. */
export interface AzureEventHubsSendPayload {
  body: unknown;
  event_hub_name?: string;
  partition_id?: string;
  properties?: Record<string, string>;
}

/** Create a payload for the Azure Event Hubs send-event action. */
export function createAzureEventHubsSendPayload(
  body: unknown,
  options?: {
    eventHubName?: string;
    partitionId?: string;
    properties?: Record<string, string>;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { body };
  if (options?.eventHubName) payload.event_hub_name = options.eventHubName;
  if (options?.partitionId) payload.partition_id = options.partitionId;
  if (options?.properties) payload.properties = options.properties;
  return payload;
}

/** Payload for the Azure Event Hubs send-batch action. */
export interface AzureEventHubsSendBatchPayload {
  events: Record<string, unknown>[];
  event_hub_name?: string;
}

/** Create a payload for the Azure Event Hubs send-batch action. */
export function createAzureEventHubsSendBatchPayload(
  events: Record<string, unknown>[],
  options?: { eventHubName?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { events };
  if (options?.eventHubName) payload.event_hub_name = options.eventHubName;
  return payload;
}

// =============================================================================
// GCP Pub/Sub Provider Payload Helpers
// =============================================================================

/** Payload for the GCP Pub/Sub publish action. */
export interface GcpPubSubPublishPayload {
  data: string;
  data_base64?: string;
  attributes?: Record<string, string>;
  ordering_key?: string;
  topic?: string;
}

/** Create a payload for the GCP Pub/Sub publish action. */
export function createGcpPubSubPublishPayload(
  data: string,
  options?: {
    dataBase64?: string;
    attributes?: Record<string, string>;
    orderingKey?: string;
    topic?: string;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { data };
  if (options?.dataBase64) payload.data_base64 = options.dataBase64;
  if (options?.attributes) payload.attributes = options.attributes;
  if (options?.orderingKey) payload.ordering_key = options.orderingKey;
  if (options?.topic) payload.topic = options.topic;
  return payload;
}

/** Payload for the GCP Pub/Sub publish-batch action. */
export interface GcpPubSubPublishBatchPayload {
  messages: Record<string, unknown>[];
  topic?: string;
}

/** Create a payload for the GCP Pub/Sub publish-batch action. */
export function createGcpPubSubPublishBatchPayload(
  messages: Record<string, unknown>[],
  options?: { topic?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { messages };
  if (options?.topic) payload.topic = options.topic;
  return payload;
}

// =============================================================================
// GCP Cloud Storage Provider Payload Helpers
// =============================================================================

/** Payload for the GCP Cloud Storage upload-object action. */
export interface GcpStorageUploadPayload {
  object_name: string;
  bucket?: string;
  body?: string;
  body_base64?: string;
  content_type?: string;
  metadata?: Record<string, string>;
}

/** Create a payload for the GCP Cloud Storage upload-object action. */
export function createGcpStorageUploadPayload(
  objectName: string,
  options?: {
    bucket?: string;
    body?: string;
    bodyBase64?: string;
    contentType?: string;
    metadata?: Record<string, string>;
  }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { object_name: objectName };
  if (options?.bucket) payload.bucket = options.bucket;
  if (options?.body !== undefined) payload.body = options.body;
  if (options?.bodyBase64) payload.body_base64 = options.bodyBase64;
  if (options?.contentType) payload.content_type = options.contentType;
  if (options?.metadata) payload.metadata = options.metadata;
  return payload;
}

/** Payload for the GCP Cloud Storage download-object action. */
export interface GcpStorageDownloadPayload {
  object_name: string;
  bucket?: string;
}

/** Create a payload for the GCP Cloud Storage download-object action. */
export function createGcpStorageDownloadPayload(
  objectName: string,
  options?: { bucket?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { object_name: objectName };
  if (options?.bucket) payload.bucket = options.bucket;
  return payload;
}

/** Payload for the GCP Cloud Storage delete-object action. */
export interface GcpStorageDeletePayload {
  object_name: string;
  bucket?: string;
}

/** Create a payload for the GCP Cloud Storage delete-object action. */
export function createGcpStorageDeletePayload(
  objectName: string,
  options?: { bucket?: string }
): Record<string, unknown> {
  const payload: Record<string, unknown> = { object_name: objectName };
  if (options?.bucket) payload.bucket = options.bucket;
  return payload;
}

// =========================================================================
// Rule Coverage
// =========================================================================

/** Options for a rule coverage analysis. */
export interface CoverageQuery {
  /** Start of the time range (RFC 3339). */
  from?: string;
  /** End of the time range (RFC 3339). */
  to?: string;
}

/** A unique combination of coverage dimensions. */
export interface CoverageKey {
  namespace: string;
  tenant: string;
  provider: string;
  action_type: string;
}

/** Per-combination coverage statistics. */
export interface CoverageEntry {
  key: CoverageKey;
  total: number;
  covered: number;
  uncovered: number;
  matched_rules: string[];
}

/** Full rule coverage report. */
export interface CoverageReport {
  scanned_from: string;
  scanned_to: string;
  total_actions: number;
  unique_combinations: number;
  fully_covered: number;
  partially_covered: number;
  uncovered: number;
  rules_loaded: number;
  entries: CoverageEntry[];
  unmatched_rules: string[];
}

/** Parse a raw CoverageReport JSON payload from the server.
 *
 * The server serializes each entry with its key fields (namespace/tenant/
 * provider/action_type) flattened at the top level, not nested under "key".
 */
export function parseCoverageReport(data: Record<string, unknown>): CoverageReport {
  const rawEntries = (data.entries as Array<Record<string, unknown>>) ?? [];
  const entries: CoverageEntry[] = rawEntries.map((e) => ({
    key: {
      namespace: String(e.namespace),
      tenant: String(e.tenant),
      provider: String(e.provider),
      action_type: String(e.action_type),
    },
    total: Number(e.total),
    covered: Number(e.covered),
    uncovered: Number(e.uncovered),
    matched_rules: (e.matched_rules as string[]) ?? [],
  }));

  return {
    scanned_from: String(data.scanned_from),
    scanned_to: String(data.scanned_to),
    total_actions: Number(data.total_actions),
    unique_combinations: Number(data.unique_combinations),
    fully_covered: Number(data.fully_covered),
    partially_covered: Number(data.partially_covered),
    uncovered: Number(data.uncovered),
    rules_loaded: Number(data.rules_loaded),
    entries,
    unmatched_rules: (data.unmatched_rules as string[]) ?? [],
  };
}

// =============================================================================
// Signing key discovery
// =============================================================================

/** One verifying key in the server's active signing keyring. */
export interface SigningKeyEntry {
  signer_id: string;
  kid: string;
  algorithm: string;
  /** Raw 32-byte Ed25519 public key, base64-encoded. */
  public_key: string;
  /** Tenant scopes this key is authorized for. `["*"]` means all. */
  tenants: string[];
  /** Namespace scopes this key is authorized for. `["*"]` means all. */
  namespaces: string[];
}

/** Response body from `GET /.well-known/acteon-signing-keys`. */
export interface SigningKeysResponse {
  keys: SigningKeyEntry[];
  /** Always equal to `keys.length`; mirrored from the server for
   * callers who only want a count. */
  count: number;
}

/** Parse a raw signing keys payload from the server.
 *
 * Tolerant of a missing `count` field: falls back to `keys.length`
 * so a minor server-side shape change doesn't break client code.
 *
 * Strict about required string fields: a missing or null
 * `signer_id`/`kid`/`algorithm`/`public_key` throws instead of
 * coercing to `"undefined"` or `"null"` — a silently-bad string
 * would sneak past `if (key.signer_id)` checks in caller code and
 * let garbage flow downstream.
 *
 * @throws {Error} with a message beginning `malformed signing keys
 *   response:` when the shape is invalid.
 */
export function parseSigningKeysResponse(
  data: Record<string, unknown>,
): SigningKeysResponse {
  if (data.keys !== undefined && !Array.isArray(data.keys)) {
    throw new Error(
      `malformed signing keys response: 'keys' should be an array, got ${typeof data.keys}`,
    );
  }
  const rawKeys = (data.keys as Array<Record<string, unknown>>) ?? [];
  const keys: SigningKeyEntry[] = rawKeys.map((k, i) => ({
    signer_id: requireString(k, "signer_id", i),
    kid: requireString(k, "kid", i),
    algorithm: requireString(k, "algorithm", i),
    public_key: requireString(k, "public_key", i),
    tenants: optionalStringList(k, "tenants", i),
    namespaces: optionalStringList(k, "namespaces", i),
  }));
  if (data.count !== undefined && typeof data.count !== "number") {
    throw new Error(
      `malformed signing keys response: 'count' should be a number, got ${typeof data.count}`,
    );
  }
  return {
    keys,
    count: typeof data.count === "number" ? data.count : keys.length,
  };
}

function requireString(
  entry: Record<string, unknown>,
  field: string,
  index: number,
): string {
  const value = entry[field];
  if (typeof value !== "string") {
    throw new Error(
      `malformed signing keys response: keys[${index}].${field} should be a string, got ${value === null ? "null" : typeof value}`,
    );
  }
  return value;
}

function optionalStringList(
  entry: Record<string, unknown>,
  field: string,
  index: number,
): string[] {
  const value = entry[field];
  if (value === undefined || value === null) {
    return [];
  }
  if (!Array.isArray(value)) {
    throw new Error(
      `malformed signing keys response: keys[${index}].${field} should be an array, got ${typeof value}`,
    );
  }
  for (const item of value) {
    if (typeof item !== "string") {
      throw new Error(
        `malformed signing keys response: keys[${index}].${field} contains non-string element of type ${typeof item}`,
      );
    }
  }
  return value as string[];
}

// ---------------------------------------------------------------------------
// Swarm runs
// ---------------------------------------------------------------------------

export interface SwarmRunSnapshot {
  runId: string;
  planId: string;
  objective: string;
  status: string;
  startedAt: string;
  finishedAt?: string;
  metrics?: Record<string, unknown>;
  error?: string;
  namespace: string;
  tenant: string;
}

export function parseSwarmRunSnapshot(data: Record<string, unknown>): SwarmRunSnapshot {
  return {
    runId: data.run_id as string,
    planId: data.plan_id as string,
    objective: data.objective as string,
    status: data.status as string,
    startedAt: data.started_at as string,
    finishedAt: (data.finished_at as string | undefined) ?? undefined,
    metrics: (data.metrics as Record<string, unknown> | undefined) ?? undefined,
    error: (data.error as string | undefined) ?? undefined,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
  };
}

export interface SwarmRunFilter {
  status?: string;
  limit?: number;
  offset?: number;
}

export function swarmRunFilterToParams(filter: SwarmRunFilter): URLSearchParams {
  const params = new URLSearchParams();

  if (filter.status !== undefined) params.set("status", filter.status);
  if (filter.limit !== undefined) params.set("limit", String(filter.limit));
  if (filter.offset !== undefined) params.set("offset", String(filter.offset));
  return params;
}

export interface ListSwarmRunsResponse {
  runs: SwarmRunSnapshot[];
  total: number;
}

export function parseListSwarmRunsResponse(data: Record<string, unknown>): ListSwarmRunsResponse {
  const runs = ((data.runs as Record<string, unknown>[]) ?? []).map(parseSwarmRunSnapshot);
  return {
    runs,
    total: (data.total as number) ?? runs.length,
  };
}

/** Stable actor metadata; descriptive kind confers no authority. */
export interface PrincipalIdentity { id: string; kind: "human" | "agent" | "service" | "system"; }
export interface TenantContext { namespace: string; tenant: string; }
export interface CredentialIdentity {
  scope: TenantContext;
  credentialId: string;
  authorityId?: string | null;
  authMethod: string;
  role: string;
  principal: PrincipalIdentity | null;
}
export function parseCredentialIdentity(data: Record<string, unknown>): CredentialIdentity {
  const scope = data.scope as TenantContext | undefined;
  if (!scope || typeof scope.namespace !== "string" || !scope.namespace || typeof scope.tenant !== "string" || !scope.tenant) throw new Error("credential tenant context missing or malformed");
  const principal = data.principal as PrincipalIdentity | null | undefined;
  return { scope, credentialId: data.credential_id as string, authMethod: data.auth_method as string,
    role: data.role as string, principal: principal ?? null, authorityId: (data.authority_id as string | null | undefined) ?? null };
}
