import { test, expect } from './fixtures'
import { readFileSync } from 'node:fs'

const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/provider-health.json', import.meta.url), 'utf8'))

test('provider health displays sample freshness and refreshes an open detail view', async ({ page }) => {
  await page.clock.install()
  let refresh = false
  await page.route('**/v1/providers/health', route => route.fulfill({ json: refresh
    ? { providers: [{ ...fixture.providers[0], healthy: false, health_check_error: 'Health probe timed out' }] }
    : fixture }))
  await page.goto('/provider-health')
  const card = page.getByRole('button', { name: /email Healthy/ })
  await expect(card).toContainText('Health checked:')
  await expect(card).toContainText('Cached up to 10s')
  await card.click()
  refresh = true
  await page.clock.fastForward(11_000)
  await expect(page.getByText('Health probe timed out', { exact: true })).toBeVisible()
})
