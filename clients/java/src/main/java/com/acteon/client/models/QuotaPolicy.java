package com.acteon.client.models;

import com.fasterxml.jackson.annotation.JsonProperty;
import com.fasterxml.jackson.databind.annotation.JsonSerialize;
import com.fasterxml.jackson.databind.annotation.JsonDeserialize;

import java.util.Map;

/**
 * A quota policy.
 */
public class QuotaPolicy {
    @JsonProperty("id")
    private String id;

    @JsonProperty("namespace")
    private String namespace;

    @JsonProperty("tenant")
    private String tenant;

    /** Provider scope: null for generic catch-all policies, or a provider name. */
    @JsonProperty("provider")
    private String provider;

    /** Principal (caller-id) scope: null to apply to every caller, or an exact caller id. */
    @JsonProperty("principal")
    private String principal;

    /** Whether this policy maintains a separate counter per authenticated caller. */
    @JsonProperty("per_principal")
    private boolean perPrincipal;

    @JsonProperty("max_actions")
    private long maxActions;

    @JsonProperty("window")
    @JsonSerialize(using = QuotaWire.WindowSerializer.class)
    @JsonDeserialize(using = QuotaWire.WindowDeserializer.class)
    private String window;

    @JsonProperty("overage_behavior")
    @JsonSerialize(using = QuotaWire.BehaviorSerializer.class)
    @JsonDeserialize(using = QuotaWire.BehaviorDeserializer.class)
    private String overageBehavior;

    @JsonProperty("enabled")
    private boolean enabled;

    @JsonProperty("created_at")
    private String createdAt;

    @JsonProperty("updated_at")
    private String updatedAt;

    @JsonProperty("description")
    private String description;

    @JsonProperty("labels")
    private Map<String, String> labels;

    public String getId() { return id; }
    public String getNamespace() { return namespace; }
    public String getTenant() { return tenant; }
    public String getProvider() { return provider; }
    public String getPrincipal() { return principal; }
    public boolean isPerPrincipal() { return perPrincipal; }
    public long getMaxActions() { return maxActions; }
    public String getWindow() { return window; }
    public String getOverageBehavior() { return overageBehavior; }
    public boolean isEnabled() { return enabled; }
    public String getCreatedAt() { return createdAt; }
    public String getUpdatedAt() { return updatedAt; }
    public String getDescription() { return description; }
    public Map<String, String> getLabels() { return labels; }
}
