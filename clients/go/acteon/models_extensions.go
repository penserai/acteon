package acteon

import (
	"time"
)

// =============================================================================
// AWS Provider Payload Helpers
// =============================================================================

// NewSnsPublishPayload creates a payload for the AWS SNS provider.
func NewSnsPublishPayload(message string) map[string]any {
	return map[string]any{
		"message": message,
	}
}

// NewSnsPublishPayloadWithOptions creates an SNS payload with optional fields.
func NewSnsPublishPayloadWithOptions(message, subject, topicArn, messageGroupID, messageDedupID string) map[string]any {
	p := NewSnsPublishPayload(message)
	if subject != "" {
		p["subject"] = subject
	}
	if topicArn != "" {
		p["topic_arn"] = topicArn
	}
	if messageGroupID != "" {
		p["message_group_id"] = messageGroupID
	}
	if messageDedupID != "" {
		p["message_dedup_id"] = messageDedupID
	}
	return p
}

// NewLambdaInvokePayload creates a payload for the AWS Lambda provider.
func NewLambdaInvokePayload(payloadData any) map[string]any {
	p := map[string]any{}
	if payloadData != nil {
		p["payload"] = payloadData
	}
	return p
}

// NewLambdaInvokePayloadWithOptions creates a Lambda payload with optional fields.
func NewLambdaInvokePayloadWithOptions(payloadData any, functionName, invocationType string) map[string]any {
	p := NewLambdaInvokePayload(payloadData)
	if functionName != "" {
		p["function_name"] = functionName
	}
	if invocationType != "" {
		p["invocation_type"] = invocationType
	}
	return p
}

// NewEventBridgePutEventPayload creates a payload for the AWS EventBridge provider.
func NewEventBridgePutEventPayload(source, detailType string, detail any) map[string]any {
	return map[string]any{
		"source":      source,
		"detail_type": detailType,
		"detail":      detail,
	}
}

// NewEventBridgePutEventPayloadWithOptions creates an EventBridge payload with optional fields.
func NewEventBridgePutEventPayloadWithOptions(source, detailType string, detail any, eventBusName string, resources []string) map[string]any {
	p := NewEventBridgePutEventPayload(source, detailType, detail)
	if eventBusName != "" {
		p["event_bus_name"] = eventBusName
	}
	if len(resources) > 0 {
		p["resources"] = resources
	}
	return p
}

// NewSqsSendMessagePayload creates a payload for the AWS SQS provider.
func NewSqsSendMessagePayload(messageBody string) map[string]any {
	return map[string]any{
		"message_body": messageBody,
	}
}

// NewSqsSendMessagePayloadWithOptions creates an SQS payload with optional fields.
func NewSqsSendMessagePayloadWithOptions(messageBody, queueURL string, delaySeconds int, messageGroupID, messageDedupID string, messageAttributes map[string]string) map[string]any {
	p := NewSqsSendMessagePayload(messageBody)
	if queueURL != "" {
		p["queue_url"] = queueURL
	}
	if delaySeconds > 0 {
		p["delay_seconds"] = delaySeconds
	}
	if messageGroupID != "" {
		p["message_group_id"] = messageGroupID
	}
	if messageDedupID != "" {
		p["message_dedup_id"] = messageDedupID
	}
	if len(messageAttributes) > 0 {
		p["message_attributes"] = messageAttributes
	}
	return p
}

// NewS3PutObjectPayload creates a payload for the AWS S3 put-object action.
func NewS3PutObjectPayload(key, body string) map[string]any {
	return map[string]any{
		"key":  key,
		"body": body,
	}
}

// NewS3PutObjectPayloadWithOptions creates an S3 put-object payload with optional fields.
func NewS3PutObjectPayloadWithOptions(key, bucket, body, bodyBase64, contentType string, metadata map[string]string) map[string]any {
	p := map[string]any{"key": key}
	if bucket != "" {
		p["bucket"] = bucket
	}
	if body != "" {
		p["body"] = body
	}
	if bodyBase64 != "" {
		p["body_base64"] = bodyBase64
	}
	if contentType != "" {
		p["content_type"] = contentType
	}
	if len(metadata) > 0 {
		p["metadata"] = metadata
	}
	return p
}

// NewS3GetObjectPayload creates a payload for the AWS S3 get-object action.
func NewS3GetObjectPayload(key string) map[string]any {
	return map[string]any{
		"key": key,
	}
}

// NewS3GetObjectPayloadWithBucket creates an S3 get-object payload with a bucket override.
func NewS3GetObjectPayloadWithBucket(key, bucket string) map[string]any {
	p := NewS3GetObjectPayload(key)
	if bucket != "" {
		p["bucket"] = bucket
	}
	return p
}

// NewS3DeleteObjectPayload creates a payload for the AWS S3 delete-object action.
func NewS3DeleteObjectPayload(key string) map[string]any {
	return map[string]any{
		"key": key,
	}
}

// NewS3DeleteObjectPayloadWithBucket creates an S3 delete-object payload with a bucket override.
func NewS3DeleteObjectPayloadWithBucket(key, bucket string) map[string]any {
	p := NewS3DeleteObjectPayload(key)
	if bucket != "" {
		p["bucket"] = bucket
	}
	return p
}

// =============================================================================
// AWS EC2 Provider Payload Helpers
// =============================================================================

// NewEc2StartInstancesPayload creates a payload for the AWS EC2 start-instances action.
func NewEc2StartInstancesPayload(instanceIDs []string) map[string]any {
	return map[string]any{
		"instance_ids": instanceIDs,
	}
}

// NewEc2StopInstancesPayload creates a payload for the AWS EC2 stop-instances action.
func NewEc2StopInstancesPayload(instanceIDs []string) map[string]any {
	return map[string]any{
		"instance_ids": instanceIDs,
	}
}

// NewEc2StopInstancesPayloadWithOptions creates an EC2 stop-instances payload with optional fields.
func NewEc2StopInstancesPayloadWithOptions(instanceIDs []string, hibernate, force bool) map[string]any {
	p := NewEc2StopInstancesPayload(instanceIDs)
	if hibernate {
		p["hibernate"] = hibernate
	}
	if force {
		p["force"] = force
	}
	return p
}

// NewEc2RebootInstancesPayload creates a payload for the AWS EC2 reboot-instances action.
func NewEc2RebootInstancesPayload(instanceIDs []string) map[string]any {
	return map[string]any{
		"instance_ids": instanceIDs,
	}
}

// NewEc2TerminateInstancesPayload creates a payload for the AWS EC2 terminate-instances action.
func NewEc2TerminateInstancesPayload(instanceIDs []string) map[string]any {
	return map[string]any{
		"instance_ids": instanceIDs,
	}
}

// NewEc2HibernateInstancesPayload creates a payload for the AWS EC2 hibernate-instances action.
func NewEc2HibernateInstancesPayload(instanceIDs []string) map[string]any {
	return map[string]any{
		"instance_ids": instanceIDs,
	}
}

// NewEc2RunInstancesPayload creates a payload for the AWS EC2 run-instances action.
func NewEc2RunInstancesPayload(imageID, instanceType string) map[string]any {
	return map[string]any{
		"image_id":      imageID,
		"instance_type": instanceType,
	}
}

// NewEc2RunInstancesPayloadWithOptions creates an EC2 run-instances payload with optional fields.
func NewEc2RunInstancesPayloadWithOptions(imageID, instanceType string, minCount, maxCount int, keyName, subnetID, userData, iamProfile string, sgIDs []string, tags map[string]string) map[string]any {
	p := NewEc2RunInstancesPayload(imageID, instanceType)
	if minCount > 0 {
		p["min_count"] = minCount
	}
	if maxCount > 0 {
		p["max_count"] = maxCount
	}
	if keyName != "" {
		p["key_name"] = keyName
	}
	if subnetID != "" {
		p["subnet_id"] = subnetID
	}
	if userData != "" {
		p["user_data"] = userData
	}
	if iamProfile != "" {
		p["iam_instance_profile"] = iamProfile
	}
	if len(sgIDs) > 0 {
		p["security_group_ids"] = sgIDs
	}
	if len(tags) > 0 {
		p["tags"] = tags
	}
	return p
}

// NewEc2AttachVolumePayload creates a payload for the AWS EC2 attach-volume action.
func NewEc2AttachVolumePayload(volumeID, instanceID, device string) map[string]any {
	return map[string]any{
		"volume_id":   volumeID,
		"instance_id": instanceID,
		"device":      device,
	}
}

// NewEc2DetachVolumePayload creates a payload for the AWS EC2 detach-volume action.
func NewEc2DetachVolumePayload(volumeID string) map[string]any {
	return map[string]any{
		"volume_id": volumeID,
	}
}

// NewEc2DetachVolumePayloadWithOptions creates an EC2 detach-volume payload with optional fields.
func NewEc2DetachVolumePayloadWithOptions(volumeID, instanceID, device string, force bool) map[string]any {
	p := NewEc2DetachVolumePayload(volumeID)
	if instanceID != "" {
		p["instance_id"] = instanceID
	}
	if device != "" {
		p["device"] = device
	}
	if force {
		p["force"] = force
	}
	return p
}

// =============================================================================
// Analytics Types
// =============================================================================

// AnalyticsQuery contains query parameters for the analytics endpoint.
type AnalyticsQuery struct {
	// Metric is the metric to query (required). One of "volume",
	// "outcome_breakdown", "top_action_types", "latency", "error_rate".
	Metric string

	// Namespace is an optional namespace filter.

	// Tenant is an optional tenant filter.

	// Provider is an optional provider filter.
	Provider string

	// ActionType is an optional action type filter.
	ActionType string

	// Outcome is an optional outcome filter.
	Outcome string

	// Interval is the time bucket interval (default "daily"). One of "hourly",
	// "daily", "weekly", "monthly".
	Interval string

	// From is an optional start of time range (RFC 3339 datetime string).
	From string

	// To is an optional end of time range (RFC 3339 datetime string).
	To string

	// GroupBy is an optional grouping dimension (e.g., "provider", "action_type",
	// "outcome").
	GroupBy string

	// TopN is an optional limit for top-N queries.
	TopN int
}

// AnalyticsBucket is a single time bucket in an analytics response.
type AnalyticsBucket struct {
	Timestamp     string   `json:"timestamp"`
	Count         int      `json:"count"`
	Group         *string  `json:"group,omitempty"`
	AvgDurationMs *float64 `json:"avg_duration_ms,omitempty"`
	P50DurationMs *float64 `json:"p50_duration_ms,omitempty"`
	P95DurationMs *float64 `json:"p95_duration_ms,omitempty"`
	P99DurationMs *float64 `json:"p99_duration_ms,omitempty"`
	ErrorRate     *float64 `json:"error_rate,omitempty"`
}

// AnalyticsTopEntry is a single entry in a top-N analytics result.
type AnalyticsTopEntry struct {
	Label      string  `json:"label"`
	Count      int     `json:"count"`
	Percentage float64 `json:"percentage"`
}

// AnalyticsResponse is the response from the analytics endpoint.
type AnalyticsResponse struct {
	Metric     string              `json:"metric"`
	Interval   string              `json:"interval"`
	From       string              `json:"from"`
	To         string              `json:"to"`
	Buckets    []AnalyticsBucket   `json:"buckets"`
	TopEntries []AnalyticsTopEntry `json:"top_entries"`
	TotalCount int                 `json:"total_count"`
}

// NewEc2DescribeInstancesPayload creates a payload for the AWS EC2 describe-instances action.
func NewEc2DescribeInstancesPayload(instanceIDs []string) map[string]any {
	p := map[string]any{}
	if len(instanceIDs) > 0 {
		p["instance_ids"] = instanceIDs
	}
	return p
}

// =============================================================================
// AWS Auto Scaling Provider Payload Helpers
// =============================================================================

// NewAsgDescribeGroupsPayload creates a payload for the AWS Auto Scaling describe-groups action.
func NewAsgDescribeGroupsPayload(groupNames []string) map[string]any {
	p := map[string]any{}
	if len(groupNames) > 0 {
		p["auto_scaling_group_names"] = groupNames
	}
	return p
}

// NewAsgSetDesiredCapacityPayload creates a payload for the AWS Auto Scaling set-desired-capacity action.
func NewAsgSetDesiredCapacityPayload(groupName string, desiredCapacity int) map[string]any {
	return map[string]any{
		"auto_scaling_group_name": groupName,
		"desired_capacity":        desiredCapacity,
	}
}

// NewAsgSetDesiredCapacityPayloadWithOptions creates an Auto Scaling set-desired-capacity payload with optional fields.
func NewAsgSetDesiredCapacityPayloadWithOptions(groupName string, desiredCapacity int, honorCooldown bool) map[string]any {
	p := NewAsgSetDesiredCapacityPayload(groupName, desiredCapacity)
	if honorCooldown {
		p["honor_cooldown"] = honorCooldown
	}
	return p
}

// NewAsgUpdateGroupPayload creates a payload for the AWS Auto Scaling update-group action.
func NewAsgUpdateGroupPayload(groupName string) map[string]any {
	return map[string]any{
		"auto_scaling_group_name": groupName,
	}
}

// NewAsgUpdateGroupPayloadWithOptions creates an Auto Scaling update-group payload with optional fields.
func NewAsgUpdateGroupPayloadWithOptions(groupName string, minSize, maxSize, desiredCapacity, defaultCooldown *int, healthCheckType string, healthCheckGracePeriod *int) map[string]any {
	p := NewAsgUpdateGroupPayload(groupName)
	if minSize != nil {
		p["min_size"] = *minSize
	}
	if maxSize != nil {
		p["max_size"] = *maxSize
	}
	if desiredCapacity != nil {
		p["desired_capacity"] = *desiredCapacity
	}
	if defaultCooldown != nil {
		p["default_cooldown"] = *defaultCooldown
	}
	if healthCheckType != "" {
		p["health_check_type"] = healthCheckType
	}
	if healthCheckGracePeriod != nil {
		p["health_check_grace_period"] = *healthCheckGracePeriod
	}
	return p
}

// =============================================================================
// Azure Blob Storage Provider Payload Helpers
// =============================================================================

// NewAzureBlobUploadPayload creates a payload for the Azure Blob Storage upload-blob action.
func NewAzureBlobUploadPayload(blobName, body string) map[string]any {
	return map[string]any{
		"blob_name": blobName,
		"body":      body,
	}
}

// NewAzureBlobUploadPayloadWithOptions creates an Azure Blob upload payload with optional fields.
func NewAzureBlobUploadPayloadWithOptions(blobName, container, body, bodyBase64, contentType string, metadata map[string]string) map[string]any {
	p := map[string]any{"blob_name": blobName}
	if container != "" {
		p["container"] = container
	}
	if body != "" {
		p["body"] = body
	}
	if bodyBase64 != "" {
		p["body_base64"] = bodyBase64
	}
	if contentType != "" {
		p["content_type"] = contentType
	}
	if len(metadata) > 0 {
		p["metadata"] = metadata
	}
	return p
}

// NewAzureBlobDownloadPayload creates a payload for the Azure Blob Storage download-blob action.
func NewAzureBlobDownloadPayload(blobName string) map[string]any {
	return map[string]any{
		"blob_name": blobName,
	}
}

// NewAzureBlobDownloadPayloadWithContainer creates an Azure Blob download payload with a container override.
func NewAzureBlobDownloadPayloadWithContainer(blobName, container string) map[string]any {
	p := NewAzureBlobDownloadPayload(blobName)
	if container != "" {
		p["container"] = container
	}
	return p
}

// NewAzureBlobDeletePayload creates a payload for the Azure Blob Storage delete-blob action.
func NewAzureBlobDeletePayload(blobName string) map[string]any {
	return map[string]any{
		"blob_name": blobName,
	}
}

// NewAzureBlobDeletePayloadWithContainer creates an Azure Blob delete payload with a container override.
func NewAzureBlobDeletePayloadWithContainer(blobName, container string) map[string]any {
	p := NewAzureBlobDeletePayload(blobName)
	if container != "" {
		p["container"] = container
	}
	return p
}

// =============================================================================
// Azure Event Hubs Provider Payload Helpers
// =============================================================================

// NewAzureEventHubsSendPayload creates a payload for the Azure Event Hubs send-event action.
func NewAzureEventHubsSendPayload(body any) map[string]any {
	return map[string]any{
		"body": body,
	}
}

// NewAzureEventHubsSendPayloadWithOptions creates an Azure Event Hubs send payload with optional fields.
func NewAzureEventHubsSendPayloadWithOptions(body any, eventHubName, partitionID string, properties map[string]string) map[string]any {
	p := NewAzureEventHubsSendPayload(body)
	if eventHubName != "" {
		p["event_hub_name"] = eventHubName
	}
	if partitionID != "" {
		p["partition_id"] = partitionID
	}
	if len(properties) > 0 {
		p["properties"] = properties
	}
	return p
}

// NewAzureEventHubsSendBatchPayload creates a payload for the Azure Event Hubs send-batch action.
func NewAzureEventHubsSendBatchPayload(events []map[string]any) map[string]any {
	return map[string]any{
		"events": events,
	}
}

// NewAzureEventHubsSendBatchPayloadWithOptions creates an Azure Event Hubs send-batch payload with optional fields.
func NewAzureEventHubsSendBatchPayloadWithOptions(events []map[string]any, eventHubName string) map[string]any {
	p := NewAzureEventHubsSendBatchPayload(events)
	if eventHubName != "" {
		p["event_hub_name"] = eventHubName
	}
	return p
}

// =============================================================================
// GCP Pub/Sub Provider Payload Helpers
// =============================================================================

// NewGcpPubSubPublishPayload creates a payload for the GCP Pub/Sub publish action.
func NewGcpPubSubPublishPayload(data string) map[string]any {
	return map[string]any{
		"data": data,
	}
}

// NewGcpPubSubPublishPayloadWithOptions creates a GCP Pub/Sub publish payload with optional fields.
func NewGcpPubSubPublishPayloadWithOptions(data, topic, orderingKey string, attributes map[string]string) map[string]any {
	p := NewGcpPubSubPublishPayload(data)
	if topic != "" {
		p["topic"] = topic
	}
	if orderingKey != "" {
		p["ordering_key"] = orderingKey
	}
	if len(attributes) > 0 {
		p["attributes"] = attributes
	}
	return p
}

// NewGcpPubSubPublishBatchPayload creates a payload for the GCP Pub/Sub publish-batch action.
func NewGcpPubSubPublishBatchPayload(messages []map[string]any) map[string]any {
	return map[string]any{
		"messages": messages,
	}
}

// NewGcpPubSubPublishBatchPayloadWithOptions creates a GCP Pub/Sub publish-batch payload with optional fields.
func NewGcpPubSubPublishBatchPayloadWithOptions(messages []map[string]any, topic string) map[string]any {
	p := NewGcpPubSubPublishBatchPayload(messages)
	if topic != "" {
		p["topic"] = topic
	}
	return p
}

// =============================================================================
// GCP Cloud Storage Provider Payload Helpers
// =============================================================================

// NewGcpStorageUploadPayload creates a payload for the GCP Cloud Storage upload-object action.
func NewGcpStorageUploadPayload(objectName, body string) map[string]any {
	return map[string]any{
		"object_name": objectName,
		"body":        body,
	}
}

// NewGcpStorageUploadPayloadWithOptions creates a GCP Cloud Storage upload payload with optional fields.
func NewGcpStorageUploadPayloadWithOptions(objectName, bucket, body, bodyBase64, contentType string, metadata map[string]string) map[string]any {
	p := map[string]any{"object_name": objectName}
	if bucket != "" {
		p["bucket"] = bucket
	}
	if body != "" {
		p["body"] = body
	}
	if bodyBase64 != "" {
		p["body_base64"] = bodyBase64
	}
	if contentType != "" {
		p["content_type"] = contentType
	}
	if len(metadata) > 0 {
		p["metadata"] = metadata
	}
	return p
}

// NewGcpStorageDownloadPayload creates a payload for the GCP Cloud Storage download-object action.
func NewGcpStorageDownloadPayload(objectName string) map[string]any {
	return map[string]any{
		"object_name": objectName,
	}
}

// NewGcpStorageDownloadPayloadWithContainer creates a GCP Cloud Storage download payload with a bucket override.
func NewGcpStorageDownloadPayloadWithContainer(objectName, bucket string) map[string]any {
	p := NewGcpStorageDownloadPayload(objectName)
	if bucket != "" {
		p["bucket"] = bucket
	}
	return p
}

// NewGcpStorageDeletePayload creates a payload for the GCP Cloud Storage delete-object action.
func NewGcpStorageDeletePayload(objectName string) map[string]any {
	return map[string]any{
		"object_name": objectName,
	}
}

// NewGcpStorageDeletePayloadWithContainer creates a GCP Cloud Storage delete payload with a bucket override.
func NewGcpStorageDeletePayloadWithContainer(objectName, bucket string) map[string]any {
	p := NewGcpStorageDeletePayload(objectName)
	if bucket != "" {
		p["bucket"] = bucket
	}
	return p
}

// CoverageKey is a unique combination of coverage dimensions.
type CoverageKey struct {
	Namespace  string `json:"namespace"`
	Tenant     string `json:"tenant"`
	Provider   string `json:"provider"`
	ActionType string `json:"action_type"`
}

// CoverageEntry holds per-combination coverage statistics.
//
// Note: the server serializes key fields flattened at the top level, so we
// embed CoverageKey to match the JSON shape.
type CoverageEntry struct {
	CoverageKey
	Total        int64    `json:"total"`
	Covered      int64    `json:"covered"`
	Uncovered    int64    `json:"uncovered"`
	MatchedRules []string `json:"matched_rules"`
}

// CoverageQuery holds options for a rule coverage analysis.
type CoverageQuery struct {
	From *time.Time
	To   *time.Time
}

// CoverageReport is the full rule coverage report.
type CoverageReport struct {
	ScannedFrom        time.Time       `json:"scanned_from"`
	ScannedTo          time.Time       `json:"scanned_to"`
	TotalActions       int64           `json:"total_actions"`
	UniqueCombinations int             `json:"unique_combinations"`
	FullyCovered       int             `json:"fully_covered"`
	PartiallyCovered   int             `json:"partially_covered"`
	Uncovered          int             `json:"uncovered"`
	RulesLoaded        int             `json:"rules_loaded"`
	Entries            []CoverageEntry `json:"entries"`
	UnmatchedRules     []string        `json:"unmatched_rules"`
}

// SigningKeyEntry is one verifying key in the server's active
// signing keyring. Mirrors the shape returned by
// GET /.well-known/acteon-signing-keys.
type SigningKeyEntry struct {
	SignerID  string `json:"signer_id"`
	Kid       string `json:"kid"`
	Algorithm string `json:"algorithm"`
	// PublicKey is a raw 32-byte Ed25519 public key, base64-encoded.
	PublicKey string `json:"public_key"`
	// Tenants scope. ["*"] means all tenants.
	Tenants []string `json:"tenants"`
	// Namespaces scope. ["*"] means all namespaces.
	Namespaces []string `json:"namespaces"`
}

// SigningKeysResponse is the body returned by the JWKS-style
// signing key discovery endpoint. Keys is empty when signing is
// disabled on the server.
type SigningKeysResponse struct {
	Keys []SigningKeyEntry `json:"keys"`
	// Count is always equal to len(Keys); mirrored from the server
	// for callers who only want a count.
	Count int `json:"count"`
}

// -----------------------------------------------------------------------
// Swarm runs
// -----------------------------------------------------------------------

// SwarmRunSnapshot is a point-in-time view of a long-running swarm goal.
type SwarmRunSnapshot struct {
	RunID      string         `json:"run_id"`
	PlanID     string         `json:"plan_id"`
	Objective  string         `json:"objective"`
	Status     string         `json:"status"`
	StartedAt  string         `json:"started_at"`
	FinishedAt *string        `json:"finished_at,omitempty"`
	Metrics    map[string]any `json:"metrics,omitempty"`
	Error      *string        `json:"error,omitempty"`
	Namespace  string         `json:"namespace"`
	Tenant     string         `json:"tenant"`
}

// SwarmRunFilter contains query parameters for ListSwarmRuns.
type SwarmRunFilter struct {
	Status string
	Limit  int
	Offset int
}

// ListSwarmRunsResponse is the response shape from GET /v1/swarm/runs.
type ListSwarmRunsResponse struct {
	Runs  []SwarmRunSnapshot `json:"runs"`
	Total int                `json:"total"`
}

// IsProviderPending reports work that needs observation instead of a new send.
func (o *ActionOutcome) IsProviderPending() bool { return o.Type == OutcomeProviderPending }

// QuotaQuery bounds discovery. Keep filters, limit and offset unchanged with Cursor.
type QuotaQuery struct {
	Provider  *string
	Principal *string
	Limit     *int
	Offset    *int
	Cursor    *string
}
