package com.acteon.client;

import com.acteon.client.models.*;
import com.acteon.client.exceptions.HttpException;
import com.sun.net.httpserver.HttpServer;
import java.net.InetSocketAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;

class DlqRecoveryTest {
    @Test void allRecoveryOperationsConsumeSharedWireContract() throws Exception {
        var mapper = JsonMapper.build();
        var fixture = mapper.readTree(Files.readString(Path.of("../contract-fixtures/dlq-recovery.json")));
        String[][] cases = {
            {"GET", "", "", "empty_page"}, {"GET", "/a%2Fb", "", "record"},
            {"POST", "/a%2Fb/claim", "claim_request", "claim"}, {"POST", "/a%2Fb/replay", "token_request", "record"},
            {"POST", "/a%2Fb/acknowledge", "acknowledge_request", "record"}, {"POST", "/a%2Fb/discard", "discard_request", "record"},
            {"POST", "/a%2Fb/resolve", "resolve_request", "record"}, {"POST", "/a%2Fb/replay", "token_request", "conflict"}
        };
        var count = new AtomicInteger();
        var failure = new AtomicReference<Throwable>();
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/dlq/entries", exchange -> {
            var c = cases[count.getAndIncrement()];
            try {
                assertEquals(c[0], exchange.getRequestMethod());
                assertEquals("/v1/dlq/entries" + c[1], exchange.getRequestURI().getRawPath());
                assertEquals("Bearer test-key", exchange.getRequestHeaders().getFirst("Authorization"));
                if (c[1].isEmpty()) assertEquals("limit=7&include_resolved=true&cursor=opaque%3Anext%2Fpage", exchange.getRequestURI().getRawQuery());
                if (!c[2].isEmpty()) assertEquals(fixture.get(c[2]), mapper.readTree(exchange.getRequestBody()));
                if (c[2].equals("token_request")) assertEquals(fixture.get("permits"), mapper.readTree(exchange.getRequestHeaders().getFirst("x-acteon-execution-permits")));
            } catch (Throwable error) { failure.compareAndSet(null,error); }
            byte[] body = (c[3].equals("conflict") ? "{\"error\":\"uncertain\"}" : fixture.get(c[3]).toString()).getBytes(java.nio.charset.StandardCharsets.UTF_8);
            exchange.sendResponseHeaders(c[3].equals("conflict") ? 409 : 200, body.length);
            exchange.getResponseBody().write(body); exchange.close();
        });
        server.start();
        try (var client = new ActeonClient("http://127.0.0.1:" + server.getAddress().getPort(), "test-key")) {
            var page = client.dlqEntries("opaque:next/page", 7, true);
            assertTrue(page.entries().isEmpty()); assertEquals("opaque:next/page", page.nextCursor());
            var entry = client.dlqEntry("a/b");
            assertEquals(fixture.get("record").get("action"), entry.action());
            assertEquals(fixture.get("record").get("replay_outcome"), entry.replayOutcome());
            var claim = client.dlqClaim("a/b", mapper.treeToValue(fixture.get("claim_request"), DlqRecovery.ClaimRequest.class));
            var permits = List.of(mapper.treeToValue(fixture.get("permits").get(0), PermitReference.class));
            client.dlqReplay("a/b", claim.claimToken(), permits);
            client.dlqAcknowledge("a/b", mapper.treeToValue(fixture.get("acknowledge_request"), DlqRecovery.AcknowledgeRequest.class));
            client.dlqDiscard("a/b", mapper.treeToValue(fixture.get("discard_request"), DlqRecovery.DiscardRequest.class));
            client.dlqResolve("a/b", mapper.treeToValue(fixture.get("resolve_request"), DlqRecovery.ResolveRequest.class));
            assertEquals(409, assertThrows(HttpException.class, () -> client.dlqReplay("a/b", claim.claimToken(), permits)).getStatus());
            if (failure.get() != null) throw new AssertionError(failure.get());
            assertEquals(8, count.get());
        } finally { server.stop(0); }
    }
    @Test void boundedCountsAndLegacyDefaultsRemainDistinct() throws Exception {
        var mapper = JsonMapper.build();
        var fixture = mapper.readTree(Files.readString(Path.of("../contract-fixtures/dlq-recovery.json")));
        var stats = mapper.treeToValue(fixture.get("stats"), DlqStatsResponse.class);
        assertTrue(stats.isRecoverable()); assertFalse(stats.isCountIsExact());
        var legacy = mapper.readValue("{\"enabled\":true,\"count\":2}", DlqStatsResponse.class);
        assertFalse(legacy.isRecoverable()); assertTrue(legacy.isCountIsExact());
    }
}
