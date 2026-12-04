import { readFileSync } from 'node:fs'
import { test, expect } from './fixtures'
const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/dlq-recovery.json', import.meta.url), 'utf8'))

test('empty continuation, lost claim response and uncertain replay preserve recovery', async ({ page }) => {
  let record = { ...fixture.record, status: 'available', action: fixture.record.action, replay_outcome: undefined, attempt_id: null, claim_owner: null, completed_at: null }
  let claimRequest: string | undefined
  let claims = 0
  let replays = 0
  await page.route('**/v1/dlq/**', async route => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.pathname.endsWith('/stats')) return route.fulfill({ json: fixture.stats })
    if (url.pathname.endsWith('/entries')) return route.fulfill({ json: url.searchParams.has('cursor') ? { entries: [{ ...record, action: undefined, replay_outcome: undefined }], next_cursor: null, examined: 1 } : fixture.empty_page })
    if (request.method() === 'GET') return route.fulfill({ json: record })
    const body = request.postDataJSON()
    if (url.pathname.endsWith('/claim')) {
      claims++
      if (claims === 1) {
        claimRequest = body.request_id
        record = { ...record, status: 'claimed', claim_expires_at: Math.floor(Date.now() / 1000) + 60, attempt_id: fixture.record.attempt_id }
        return route.fulfill({ status: 503, json: { error: 'claim response lost' } })
      }
      expect(body.request_id).toBe(claimRequest)
      return route.fulfill({ json: { entry: record, claim_token: fixture.claim.claim_token, expires_at: record.claim_expires_at } })
    }
    if (url.pathname.endsWith('/replay')) {
      replays++
      expect(body).toEqual(fixture.token_request)
      record = { ...record, status: 'replaying' }
      return route.fulfill({ status: 503, json: { error: 'outcome not recorded' } })
    }
    expect(url.pathname).toMatch(/\/resolve$/)
    expect(body).toEqual(fixture.resolve_request)
    record = { ...record, status: 'acknowledged', resolution: body.evidence, resolved_by: 'operator' }
    return route.fulfill({ json: record })
  })
  await page.goto('/dlq')
  await expect(page.getByText('Lower bound; browse all pages.')).toBeVisible()
  await expect(page.getByText('No matching entries on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await page.getByRole('button', { name: 'Inspect and recover' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('button', { name: 'Claim or recover claim' }).click()
  await expect(page.getByText('Claim not confirmed', { exact: true })).toBeVisible()
  await dialog.getByRole('button', { name: 'Claim or recover claim' }).click()
  await dialog.getByRole('button', { name: 'Review replay', exact: true }).click()
  expect(replays).toBe(0)
  await dialog.getByRole('button', { name: 'Confirm operation' }).click()
  await expect(dialog.getByText('Replay started but its result is unknown.', { exact: false })).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Review replay', exact: true })).toHaveCount(0)
  await dialog.getByLabel('Resolution evidence or discard reason').fill(fixture.resolve_request.evidence)
  await dialog.getByRole('button', { name: 'Reconcile as acknowledged' }).click()
  await dialog.getByRole('button', { name: 'Confirm operation' }).click()
  await expect(dialog.getByText('acknowledged', { exact: true })).toBeVisible()
  expect(claims).toBe(2)
  expect(replays).toBe(1)
})

test('viewer sees failure metadata without recovery controls or payload requests', async ({ page }) => {
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: { credential_id: 'viewer', auth_method: 'api_key', role: 'viewer', scope: { namespace: 'notifications', tenant: 'tenant-1' }, principal: null } }))
  await page.route('**/v1/dlq/stats', route => route.fulfill({ json: fixture.stats }))
  await page.route('**/v1/dlq/entries**', route => {
    expect(new URL(route.request().url()).pathname).toBe('/v1/dlq/entries')
    expect(route.request().method()).toBe('GET')
    return route.fulfill({ json: fixture.page })
  })
  await page.goto('/dlq')
  await expect(page.getByText('connection reset', { exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Inspect and recover' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Drain All' })).toHaveCount(0)
})
