package com.acteon.client;

import com.acteon.client.models.CreateQuotaRequest;
import com.acteon.client.models.QuotaPolicy;
import com.acteon.client.models.UpdateQuotaRequest;
import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;

class QuotasContractTest {
    @Test void falseFlagsAndEmptyReplacementsSurviveSerialization() throws Exception {
        var mapper = JsonMapper.build();
        var fixture = mapper.readTree(Files.readString(Path.of("../contract-fixtures/quotas.json")));
        var create = mapper.treeToValue(fixture.get("create"), CreateQuotaRequest.class);
        assertEquals(fixture.get("create"), mapper.readTree(mapper.writeValueAsString(create)));
        var update = mapper.treeToValue(fixture.get("update"), UpdateQuotaRequest.class);
        assertEquals(fixture.get("update"), mapper.readTree(mapper.writeValueAsString(update)));
        var legacy = mapper.treeToValue(fixture.get("legacy_create"), CreateQuotaRequest.class);
        assertNull(legacy.getEnabled());
        assertFalse(mapper.valueToTree(legacy).has("enabled"));
    }

    @Test void structuredWindowsAndBehaviorsPreserveNativeStrings() throws Exception {
        var mapper = JsonMapper.build();
        var fixture = mapper.readTree(Files.readString(Path.of("../contract-fixtures/quotas.json")));
        for (var entry : fixture.get("structured")) {
            var create = mapper.treeToValue(entry.get("native_create"), CreateQuotaRequest.class);
            assertEquals(entry.get("wire_create"), mapper.readTree(mapper.writeValueAsString(create)));
            var policy = mapper.treeToValue(entry.get("wire_response"), QuotaPolicy.class);
            assertEquals("120", policy.getWindow());
            assertEquals(create.getOverageBehavior(), policy.getOverageBehavior());
            assertEquals(entry.get("wire_response"), mapper.readTree(mapper.writeValueAsString(policy)));
            var update = new UpdateQuotaRequest();
            update.setOverageBehavior(policy.getOverageBehavior());
            assertEquals(entry.get("wire_create").get("overage_behavior"), mapper.valueToTree(update).get("overage_behavior"));
        }
    }
}
