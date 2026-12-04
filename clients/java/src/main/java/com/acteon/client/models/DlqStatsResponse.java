package com.acteon.client.models;

/**
 * Response for DLQ stats endpoint.
 */
public class DlqStatsResponse {
    private boolean enabled;
    private int count;
    private boolean recoverable;
    @com.fasterxml.jackson.annotation.JsonProperty("count_is_exact")
    private boolean countIsExact = true;
    public boolean isRecoverable() { return recoverable; }
    public void setRecoverable(boolean recoverable) { this.recoverable = recoverable; }
    public boolean isCountIsExact() { return countIsExact; }
    public void setCountIsExact(boolean value) { countIsExact = value; }


    public boolean isEnabled() { return enabled; }
    public void setEnabled(boolean enabled) { this.enabled = enabled; }

    public int getCount() { return count; }
    public void setCount(int count) { this.count = count; }
}
