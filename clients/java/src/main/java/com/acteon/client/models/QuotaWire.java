package com.acteon.client.models;

import com.fasterxml.jackson.core.JsonGenerator;
import com.fasterxml.jackson.core.JsonParser;
import com.fasterxml.jackson.databind.DeserializationContext;
import com.fasterxml.jackson.databind.JsonDeserializer;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.JsonSerializer;
import com.fasterxml.jackson.databind.SerializerProvider;
import java.io.IOException;

/** Wire codecs that retain the SDK's string accessors for quota enum values. */
public final class QuotaWire {
    private QuotaWire() {}

    public static final class BehaviorSerializer extends JsonSerializer<String> {
        @Override public void serialize(String value, JsonGenerator output, SerializerProvider provider) throws IOException {
            String kind = value.startsWith("degrade:") ? "degrade" : value.startsWith("notify:") ? "notify" : null;
            if (kind == null) { output.writeString(value); return; }
            output.writeStartObject();
            output.writeObjectFieldStart(kind);
            output.writeStringField(kind.equals("degrade") ? "fallback_provider" : "target", value.substring(kind.length() + 1));
            output.writeEndObject();
            output.writeEndObject();
        }
    }

    public static final class BehaviorDeserializer extends JsonDeserializer<String> {
        @Override public String deserialize(JsonParser input, DeserializationContext context) throws IOException {
            JsonNode value = input.getCodec().readTree(input);
            if (value.isTextual()) return value.asText();
            for (String kind : new String[]{"degrade", "notify"}) {
                JsonNode target = value.path(kind).path(kind.equals("degrade") ? "fallback_provider" : "target");
                if (target.isTextual()) return kind + ":" + target.asText();
            }
            return (String) context.handleUnexpectedToken(String.class, input);
        }
    }

    public static final class WindowDeserializer extends JsonDeserializer<String> {
        @Override public String deserialize(JsonParser input, DeserializationContext context) throws IOException {
            JsonNode value = input.getCodec().readTree(input);
            if (value.isTextual()) return value.asText();
            JsonNode seconds = value.path("custom").path("seconds");
            if (seconds.isIntegralNumber() && seconds.canConvertToLong() && seconds.asLong() >= 0) return seconds.asText();
            return (String) context.handleUnexpectedToken(String.class, input);
        }
    }

    public static final class WindowSerializer extends JsonSerializer<String> {
        @Override public void serialize(String value, JsonGenerator output, SerializerProvider provider) throws IOException {
            long seconds;
            try { seconds = Long.parseLong(value); }
            catch (NumberFormatException exception) { output.writeString(value); return; }
            output.writeStartObject();
            output.writeObjectFieldStart("custom");
            output.writeNumberField("seconds", seconds);
            output.writeEndObject();
            output.writeEndObject();
        }
    }
}
