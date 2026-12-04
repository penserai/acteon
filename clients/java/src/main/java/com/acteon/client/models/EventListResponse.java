package com.acteon.client.models;

import java.util.List;

/**
 * Response from listing events.
 */
public class EventListResponse {
    private List<EventState> events;
    private int count;
    @com.fasterxml.jackson.annotation.JsonProperty("next_cursor")
    private String nextCursor;
    private int examined;
    @com.fasterxml.jackson.annotation.JsonProperty("index_migration")
    private boolean indexMigration;
    public String getNextCursor() { return nextCursor; }
    public int getExamined() { return examined; }
    public boolean isIndexMigration() { return indexMigration; }


    public List<EventState> getEvents() {
        return events;
    }

    public void setEvents(List<EventState> events) {
        this.events = events;
    }

    public int getCount() {
        return count;
    }

    public void setCount(int count) {
        this.count = count;
    }
}
