package com.acteon.client.models;

import com.fasterxml.jackson.annotation.JsonProperty;

import java.util.List;

/**
 * Response from listing quota policies.
 */
public class ListQuotasResponse {
    @JsonProperty("quotas")
    private List<QuotaPolicy> quotas;

    @JsonProperty("count")
    private int count;

    @JsonProperty("next_cursor")
    private String nextCursor;
    @JsonProperty("examined")
    private int examined;
    @JsonProperty("index_migration")
    private boolean indexMigration;
    public String getNextCursor() { return nextCursor; }
    public int getExamined() { return examined; }
    public boolean isIndexMigration() { return indexMigration; }

    public List<QuotaPolicy> getQuotas() { return quotas; }
    public int getCount() { return count; }
}
