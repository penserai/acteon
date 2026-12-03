import { test, expect } from './fixtures'
import { readFileSync } from 'node:fs'

const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/bus-approvals.json', import.meta.url), 'utf8'))

test('blocked approvals require explicit retry and uncertain publication stays visible', async ({ page }) => {
  await page.route('https://fonts.googleapis.com/**', route => route.fulfill({ contentType: 'text/css', body: '' }))
  await page.route('https://fonts.gstatic.com/**', route => route.abort())
  await page.addInitScript(() => localStorage.setItem('acteon-token', 'browser-key'))
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: 'browser', auth_method: 'api_key', role: 'operator',
    scope: { namespace: 'agents', tenant: 'demo' }, principal: null,
  } }))
  await page.route('**/v1/stream', route => route.fulfill({ contentType: 'text/event-stream', body: ': ready\n\n' }))
  let approval = fixture.blocked
  const decisions: unknown[] = []
  await page.route('**/v1/bus/approvals?*', route => route.fulfill({ json: { approvals: [approval], count: 1 } }))
  await page.route('**/v1/bus/approvals', route => route.fulfill({ json: { approvals: [approval], count: 1 } }))
  await page.route('**/v1/bus/approvals/appr-1/approve', async route => {
    expect(route.request().headers().authorization).toBe('Bearer browser-key')
    decisions.push(route.request().postDataJSON())
    approval = fixture.uncertain.approval
    await route.fulfill({ status: 202, json: fixture.uncertain })
  })
  await page.goto('/bus?tab=approvals&approval_id=appr-1')
  const card = page.getByRole('article', { name: 'Approval appr-1' })
  await expect(card).toContainText('Delivery blocked:')
  await expect(card).toContainText('Automatic retries are paused.')
  await expect(card.getByPlaceholder('decided_by (locked: original-operator)')).toBeDisabled()
  await expect(card.getByRole('button', { name: 'Reject', exact: true })).toHaveCount(0)
  expect(decisions).toEqual([])
  await card.getByRole('button', { name: 'Retry produce', exact: true }).click()
  await expect(page.getByRole('alert')).toContainText('Published; finalization uncertain')
  await expect(card).toContainText('Delivery is incomplete or its receipt is uncertain.')
  await expect(card).not.toContainText('Delivery blocked:')
  expect(decisions).toEqual([{ decided_by: 'original-operator' }])
  await expect(card.getByText('approving', { exact: true })).toBeVisible()
})
