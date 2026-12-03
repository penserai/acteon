import { test, expect } from './fixtures'

import { configFixture } from './api-data'

test.describe('Settings', () => {
  test.beforeEach(async ({ page }) => {
    await page.route('**/admin/config', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(configFixture),
      }),
    )
    await page.route('**/health', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ status: 'ok', metrics: { dispatched: 0, executed: 0, deduplicated: 0, suppressed: 0, rerouted: 0, throttled: 0, failed: 0, llm_guardrail_allowed: 0, llm_guardrail_denied: 0, llm_guardrail_errors: 0, chains_started: 0, chains_completed: 0, chains_failed: 0, chains_cancelled: 0 } }),
      }),
    )
  })

  test('default settings route redirects to server config', async ({ page }) => {
    await page.goto('/settings')
    await page.waitForURL('**/settings/config')
    await expect(page.getByRole('heading', { name: 'Server Config' })).toBeVisible()
  })

  test('server config page shows configuration cards', async ({ page }) => {
    await page.goto('/settings/config')
    await expect(page.getByRole('heading', { name: 'Server Config' })).toBeVisible()
    await expect(page.getByText('127.0.0.1')).toBeVisible()
    await expect(page.getByText('8080')).toBeVisible()
  })

  test('theme toggle shows three options', async ({ page }) => {
    await page.goto('/settings/config')
    await expect(page.getByRole('button', { name: 'System', exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Light', exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Dark', exact: true })).toBeVisible()
  })

  test('theme toggle switches between modes', async ({ page }) => {

    await page.goto('/settings/config')

    await page.getByRole('button', { name: 'Dark', exact: true }).click()
    await expect(page.locator('html')).toHaveClass(/dark/)

    await page.getByRole('button', { name: 'Light', exact: true }).click()
    await expect(page.locator('html')).not.toHaveClass(/dark/)
  })

  test('theme persists after page reload', async ({ page }) => {

    await page.goto('/settings/config')

    await page.getByRole('button', { name: 'Dark', exact: true }).click()
    await expect(page.locator('html')).toHaveClass(/dark/)

    await page.reload()
    await expect(page.locator('html')).toHaveClass(/dark/)

    // Restore to system
    await page.getByRole('button', { name: 'System', exact: true }).click()
  })

  test('rate limiting page loads', async ({ page }) => {
    await page.goto('/settings/rate-limiting')
    await expect(page.getByRole('heading', { name: 'Rate Limiting', exact: true })).toBeVisible()
  })

  test('auth page loads', async ({ page }) => {
    await page.goto('/settings/auth')
    await expect(page.getByRole('heading', { name: 'Auth & Users', exact: true })).toBeVisible()
  })

  test('providers settings page loads', async ({ page }) => {
    await page.goto('/settings/providers')
    await expect(page.getByRole('heading', { name: 'Providers', exact: true })).toBeVisible()
  })

  test('llm guardrail page loads', async ({ page }) => {
    await page.goto('/settings/llm')
    await expect(page.getByRole('heading', { name: 'LLM Guardrail', exact: true })).toBeVisible()
  })

  test('telemetry page loads', async ({ page }) => {
    await page.goto('/settings/telemetry')
    await expect(page.getByRole('heading', { name: 'Telemetry', exact: true })).toBeVisible()
  })

  test('background tasks page loads', async ({ page }) => {
    await page.goto('/settings/background')
    await expect(page.getByRole('heading', { name: 'Background Tasks', exact: true })).toBeVisible()
  })
})
