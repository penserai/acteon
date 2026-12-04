import { test as base, expect } from '@playwright/test'
import { configFixture } from './api-data'
import type { AuditRecord, ChainSummary, MetricsResponse } from '../src/types'

export { expect }
export type { Page } from '@playwright/test'

export const auditRecord: AuditRecord = {
  id: 'audit-1', action_id: 'action-1', namespace: 'prod', tenant: 'acme', provider: 'slack',
  action_type: 'send_message', verdict: 'allow', outcome: 'executed',
  action_payload: { text: 'hello' }, verdict_details: {}, outcome_details: {}, metadata: {},
  dispatched_at: '2026-12-02T00:00:00Z', completed_at: '2026-12-02T00:00:01Z', duration_ms: 1000,
  caller_id: 'browser', auth_method: 'api_key',
}
export const chain: ChainSummary = {
  chain_id: 'chain-1', chain_name: 'notify', status: 'completed', current_step: 1, total_steps: 1,
  started_at: '2026-12-02T00:00:00Z', updated_at: '2026-12-02T00:00:01Z',
}
export const metrics: MetricsResponse = {
  dispatched: 12, executed: 10, failed: 1, deduplicated: 1, suppressed: 0, rerouted: 0, throttled: 0,
  pending_approval: 1, circuit_open: 0, scheduled: 0,
  chains_started: 1, chains_completed: 1, chains_failed: 0, chains_cancelled: 0,
}
export const pendingApproval = {
  token: 'approval-1', status: 'pending', rule: 'operator-review', message: 'Review the notification',
  created_at: '2026-12-02T00:00:00Z', expires_at: '2099-01-01T00:00:00Z',
}
const rule = { name: 'notify-rule', priority: 1, description: 'Notify operators', enabled: true }
const circuit = { provider: 'slack', state: 'closed', failure_threshold: 5, success_threshold: 2, recovery_timeout_seconds: 60 }

// Every functional spec uses an isolated API. Test-specific routes override
// these defaults; unknown API requests fail the test and never reach a backend.
export const test = base.extend<{ apiKey: string }>({
  apiKey: ['browser-key', { option: true }],
  page: async ({ page, apiKey }, runTest) => {
    const unexpected: string[] = []
    const pageErrors: string[] = []
    page.on('pageerror', error => pageErrors.push(error.message))
    await page.addInitScript(key => {
      if (!localStorage.getItem('acteon-token')) localStorage.setItem('acteon-token', key)
    }, apiKey)
    await page.route('https://fonts.googleapis.com/**', route => route.fulfill({ contentType: 'text/css', body: '' }))
    await page.route('https://fonts.gstatic.com/**', route => route.abort())
    await page.route(/\/(v1|admin|a2a)\/|\/health(?:\?|$)|\/metrics(?:\?|$)/, async route => {
      const path = new URL(route.request().url()).pathname
      const method = route.request().method()
      const defaults: Record<string, unknown> = {
        '/v1/auth/identity': { credential_id: 'browser', auth_method: 'api_key', role: 'operator', scope: { namespace: 'prod', tenant: 'acme' }, principal: null },
        '/health': { status: 'ok', metrics },
        '/metrics': metrics,
        '/admin/config': { ...configFixture, rules: { ...configFixture.rules, directory: '/etc/acteon/rules' }, providers: [{ name: 'slack', provider_type: 'slack', url: null, header_count: 0 }] },
        '/v1/rules': [rule],
        '/v1/audit': { records: [auditRecord], total: 1, limit: 50, offset: 0 },
        '/v1/audit/action-1': auditRecord,
        '/v1/approvals': { approvals: [pendingApproval], count: 1 },
        '/admin/circuit-breakers': { circuit_breakers: [circuit] },
        '/v1/providers/health': { providers: [{ provider: 'slack', healthy: true, circuit_breaker_state: 'closed', total_requests: 10, successes: 10, failures: 0, success_rate: 1, avg_latency_ms: 5, p50_latency_ms: 5, p95_latency_ms: 7, p99_latency_ms: 8 }] },
        '/v1/chains': { chains: [chain] },
        '/v1/chains/chain-1': { ...chain, namespace: 'prod', tenant: 'acme', steps: [], execution_path: [] },
        '/v1/chains/chain-1/dag': { chain_name: 'notify', nodes: [], edges: [], execution_path: [] },
        '/v1/executions/chain-1/history': { events: [] },
        '/v1/dlq/stats': { enabled: true, count: 0, recoverable: true, count_is_exact: true },
        '/v1/dlq/entries': { entries: [], next_cursor: null, examined: 0 },
        '/v1/retention': { policies: [], count: 0 },
        '/v1/timeline/ledger/status': { records: 0, bytes: 0, pending: 0, oldestReceivedAt: null },
      }
      if (path === '/v1/stream' && method === 'GET') {
        await route.fulfill({ contentType: 'text/event-stream', body: ': ready\n\n' })
      } else if (method === 'GET' && path in defaults) {
        await route.fulfill({ json: defaults[path] })
      } else {
        unexpected.push(`${method} ${path}`)
        await route.fulfill({ status: 501, json: { error: `No browser fixture for ${method} ${path}` } })
      }
    })
    await runTest(page)
    expect(pageErrors, 'Browser pages must not crash').toEqual([])
    expect(unexpected, 'Every API interaction must have an explicit browser fixture').toEqual([])
  },
})
