package com.acteon.client.models;

import com.fasterxml.jackson.annotation.JsonProperty;

import java.util.List;

/**
 * Response from listing template profiles.
 */
public class ListProfilesResponse {
    @JsonProperty("profiles")
    private List<TemplateProfileInfo> profiles;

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

    public List<TemplateProfileInfo> getProfiles() { return profiles; }
    public int getCount() { return count; }
}
