package com.acteon.client;

import com.acteon.client.exceptions.*;
import com.acteon.client.models.*;
import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.ObjectMapper;

import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import javax.net.ssl.KeyManager;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;


abstract class ActeonClientBase implements AutoCloseable {
    protected final String baseUrl;
    protected final HttpClient httpClient;
    protected final ObjectMapper objectMapper;
    protected final String apiKey;

    protected ActeonClientBase(String baseUrl, String apiKey, Duration timeout) {
        this.baseUrl = baseUrl.replaceAll("/$", "");
        this.apiKey = apiKey;
        this.objectMapper = JsonMapper.build();
        this.httpClient = HttpClient.newBuilder()
            .connectTimeout(timeout)
            .build();
    }

    protected ActeonClientBase(String baseUrl, String apiKey, Duration timeout, ActeonClient.TlsConfig tlsConfig) {
        this.baseUrl = baseUrl.replaceAll("/$", "");
        this.apiKey = apiKey;
        this.objectMapper = JsonMapper.build();
        HttpClient.Builder builder = HttpClient.newBuilder().connectTimeout(timeout);
        if (tlsConfig != null) {
            try {
                SSLContext sslContext = buildSslContext(tlsConfig);
                builder.sslContext(sslContext);
            } catch (Exception e) {
                throw new RuntimeException("Failed to configure TLS: " + e.getMessage(), e);
            }
        }
        this.httpClient = builder.build();
    }

    public com.fasterxml.jackson.databind.JsonNode platformRequest(
        PlatformOperation operation, Map<String, String> pathParameters,
        Map<String, List<String>> query, Object body) throws ActeonException {
        if ((operation == PlatformOperation.GOVERNANCE_MUTATE_REGISTRY || operation == PlatformOperation.GOVERNANCE_REGISTRY_PROJECTION) && httpClient.followRedirects() != HttpClient.Redirect.NEVER)
            throw new ActeonException("registry management requires redirects disabled");
        Map<String, String> values = pathParameters == null ? Map.of() : pathParameters;
        if (!values.keySet().equals(new java.util.HashSet<>(java.util.Arrays.asList(operation.parameters)))) {
            throw new IllegalArgumentException("Incorrect path parameters");
        }
        String path = operation.path;
        for (String key : operation.parameters) {
            String value = values.get(key);
            if (value == null || value.isEmpty() || value.equals(".") || value.equals("..")) {
                throw new IllegalArgumentException("Empty and dot path segments are not allowed");
            }
            path = path.replace("{" + key + "}", URLEncoder.encode(value, StandardCharsets.UTF_8).replace("+", "%20"));
        }
        if (operation.method.equals("GET") && body != null) throw new IllegalArgumentException("GET operations do not accept a body");
        List<String> pairs = new ArrayList<>();
        if (query != null) query.forEach((key, items) -> items.forEach(value -> pairs.add(
            URLEncoder.encode(key, StandardCharsets.UTF_8) + "=" + URLEncoder.encode(value, StandardCharsets.UTF_8))));
        if (!pairs.isEmpty()) path += "?" + String.join("&", pairs);
        try {
            HttpRequest request = requestBuilder(path).method(operation.method, body == null
                ? HttpRequest.BodyPublishers.noBody()
                : HttpRequest.BodyPublishers.ofString(objectMapper.writeValueAsString(body))).build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() < 200 || response.statusCode() >= 300) throw new HttpException(response.statusCode(), response.body());
            if (response.statusCode() == 204) return objectMapper.nullNode();
            return operation.text ? objectMapper.getNodeFactory().textNode(response.body()) : objectMapper.readTree(response.body());
        } catch (IOException e) { throw new ConnectionException(e.getMessage(), e); }
        catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new ConnectionException("Request interrupted", e); }
    }

    protected HttpRequest.Builder requestBuilder(String path) {
        HttpRequest.Builder builder = HttpRequest.newBuilder()
            .uri(URI.create(baseUrl + path))
            .header("Content-Type", "application/json");

        if (apiKey != null && !apiKey.isEmpty()) {
            builder.header("Authorization", "Bearer " + apiKey);
        }

        return builder;
    }

    /**
     * A2A request builder. Lets callers attach extra headers (used
     * by the A2A surface to set {@code A2A-Version}) and optionally
     * suppress the {@code Authorization} header (used by the
     * unauthenticated discovery endpoint).
     */
    protected HttpRequest.Builder a2aRequestBuilder(
        String path,
        java.util.Map<String, String> extraHeaders,
        boolean skipAuth
    ) {
        HttpRequest.Builder builder = HttpRequest.newBuilder()
            .uri(URI.create(baseUrl + path))
            .header("Content-Type", "application/json");

        if (!skipAuth && apiKey != null && !apiKey.isEmpty()) {
            builder.header("Authorization", "Bearer " + apiKey);
        }
        if (extraHeaders != null) {
            for (java.util.Map.Entry<String, String> e : extraHeaders.entrySet()) {
                builder.header(e.getKey(), e.getValue());
            }
        }
        return builder;
    }

    protected <T> T parseResponse(HttpResponse<String> response, Class<T> clazz) throws IOException {
        return objectMapper.readValue(response.body(), clazz);
    }

    protected <T> T parseResponse(HttpResponse<String> response, TypeReference<T> typeRef) throws IOException {
        return objectMapper.readValue(response.body(), typeRef);
    }

    @Override
    public void close() {
        // HttpClient doesn't need explicit closing in Java 11+
    }


    /** Inspect this credential's stable principal binding. */
    public CredentialIdentity identity() throws ActeonException {
        var node = platformRequest(PlatformOperation.AUTH_IDENTITY, null, null, null);
        try {
            return objectMapper.treeToValue(node, CredentialIdentity.class);
        } catch (IOException e) {
            throw new ConnectionException("Malformed identity response", e);
        }
    }


    protected static SSLContext buildSslContext(ActeonClient.TlsConfig config) throws Exception {
        KeyManager[] keyManagers = null;
        TrustManager[] trustManagers = null;

        // Client certificate (mTLS)
        if (config.clientCertPath != null && config.clientKeyPath != null) {
            KeyStore keyStore = KeyStore.getInstance("PKCS12");
            keyStore.load(null, null);

            CertificateFactory cf = CertificateFactory.getInstance("X.509");
            try (InputStream certStream = new FileInputStream(config.clientCertPath)) {
                java.security.cert.Certificate cert = cf.generateCertificate(certStream);

                // Read the private key - for simplicity, load via KeyStore
                // Java's standard library doesn't directly read PEM keys,
                // so we load them into a PKCS12 keystore.
                KeyStore clientStore = KeyStore.getInstance("PKCS12");
                try (InputStream p12Stream = new FileInputStream(config.clientKeyPath)) {
                    clientStore.load(p12Stream, new char[0]);
                }
                KeyManagerFactory kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
                kmf.init(clientStore, new char[0]);
                keyManagers = kmf.getKeyManagers();
            }
        }

        // Custom CA or trust-all
        if (config.trustAllCerts) {
            trustManagers = new TrustManager[]{
                new X509TrustManager() {
                    public void checkClientTrusted(java.security.cert.X509Certificate[] chain, String authType) {}
                    public void checkServerTrusted(java.security.cert.X509Certificate[] chain, String authType) {}
                    public java.security.cert.X509Certificate[] getAcceptedIssuers() { return new java.security.cert.X509Certificate[0]; }
                }
            };
        } else if (config.caCertPath != null) {
            CertificateFactory cf = CertificateFactory.getInstance("X.509");
            KeyStore trustStore = KeyStore.getInstance(KeyStore.getDefaultType());
            trustStore.load(null, null);
            try (InputStream caStream = new FileInputStream(config.caCertPath)) {
                java.security.cert.Certificate caCert = cf.generateCertificate(caStream);
                trustStore.setCertificateEntry("custom-ca", caCert);
            }
            TrustManagerFactory tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            tmf.init(trustStore);
            trustManagers = tmf.getTrustManagers();
        }

        SSLContext sslContext = SSLContext.getInstance("TLS");
        sslContext.init(keyManagers, trustManagers, null);
        return sslContext;
    }

}
