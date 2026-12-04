package com.acteon.client;

import com.sun.net.httpserver.HttpServer;
import java.net.InetSocketAddress;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;

class RetentionPaginationTest {
    @Test void emptyRetentionPageContinuesWithOpaqueCursor() throws Exception {
        var mapper = JsonMapper.build();
        var fixture = mapper.readTree(Files.readString(Path.of("../contract-fixtures/retention-pagination.json")));
        var count = new AtomicInteger();
        var failure = new AtomicReference<Throwable>();
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/retention", exchange -> {
            int index = count.getAndIncrement();
            try {
                assertEquals("GET", exchange.getRequestMethod());
                assertEquals("Bearer test-key", exchange.getRequestHeaders().getFirst("Authorization"));
                String query = "limit=7&offset=3";
                if (index > 0) query = "cursor=" + URLEncoder.encode(fixture.get("empty_page").get("next_cursor").asText(), StandardCharsets.UTF_8) + "&" + query;
                assertEquals(query, exchange.getRequestURI().getRawQuery());
            } catch (Throwable error) { failure.compareAndSet(null, error); }
            byte[] body = fixture.get(index == 0 ? "empty_page" : "page").toString().getBytes(StandardCharsets.UTF_8);
            exchange.sendResponseHeaders(200, body.length);
            exchange.getResponseBody().write(body); exchange.close();
        });
        server.start();
        try (var client = new ActeonClient("http://127.0.0.1:" + server.getAddress().getPort(), "test-key")) {
            var first = client.listRetention(7, 3);
            assertTrue(first.getPolicies().isEmpty()); assertEquals(0, first.getCount());
            assertTrue(first.isIndexMigration()); assertEquals(3, first.getExamined());
            var last = client.listRetention(7, 3, first.getNextCursor());
            assertNull(last.getNextCursor()); assertFalse(last.isIndexMigration());
            assertEquals(1, last.getExamined()); assertEquals(1, last.getCount());
            assertEquals("retention-a", last.getPolicies().get(0).getId());
            assertNull(last.getPolicies().get(0).getStateTtlSeconds());
            assertNull(last.getPolicies().get(0).getEventTtlSeconds());
            if (failure.get() != null) throw new AssertionError(failure.get());
            assertEquals(2, count.get());
        } finally { server.stop(0); }
    }
}
