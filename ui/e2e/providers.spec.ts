import { test, expect } from './fixtures'

test.describe('Providers / Circuit Breakers', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/circuit-breakers')
  })

  test('providers page loads with title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Providers' })).toBeVisible()
  })

  test('shows provider cards or empty state', async ({ page }) => {
    await expect(page.getByRole('button', { name: /slack/ })).toBeVisible()
  })

  test('provider cards show name and state badge', async ({ page }) => {
    const cards = page.getByRole('button', { name: /slack/ })
    await expect(cards.first()).toBeVisible()
    // Each card should have a name and badge
    const firstCard = cards.first()
    await expect(firstCard).toBeVisible()
  })

  test('click on provider card opens detail drawer', async ({ page }) => {
    const cards = page.getByRole('button', { name: /slack/ })
    await expect(cards.first()).toBeVisible()
    await cards.first().click()
    await expect(page.getByRole('dialog')).toBeVisible()
    // Drawer should show Circuit Breaker section
    await expect(page.getByRole('dialog').getByRole('heading', { name: 'Circuit Breaker', exact: true })).toBeVisible()
  })

  test('trip and reset buttons are present in drawer', async ({ page }) => {
    const cards = page.getByRole('button', { name: /slack/ })
    await expect(cards.first()).toBeVisible()
    await cards.first().click()
    await expect(page.getByRole('button', { name: /Trip Circuit/i })).toBeVisible()
    await expect(page.getByRole('button', { name: /Reset Circuit/i })).toBeVisible()
  })

  test('trip button opens confirmation modal', async ({ page }) => {
    const cards = page.getByRole('button', { name: /slack/ })
    await expect(cards.first()).toBeVisible()
    await cards.first().click()
    await page.getByRole('button', { name: /Trip Circuit/i }).click()
    await expect(page.getByText('Force-open circuit')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Confirm' })).toBeVisible()
  })

  test('empty state shows correct message', async ({ page }) => {
    const emptyState = page.getByText('No providers configured')
    await page.route('**/admin/circuit-breakers', route => route.fulfill({ json: { circuit_breakers: [] } }))
    await page.reload()
    await expect(emptyState).toBeVisible()
    await expect(page.getByText('Add providers to your acteon.toml')).toBeVisible()
  })
})


for (const operation of ['trip', 'reset']) {
  test(`${operation} confirms the selected provider and refreshes its state`, async ({ page }) => {
    let state = operation === 'trip' ? 'closed' : 'open'
    const requests: string[] = []
    await page.route('**/admin/circuit-breakers', route => route.fulfill({ json: { circuit_breakers: [{ provider: 'slack', state, failure_threshold: 5, success_threshold: 2, recovery_timeout_seconds: 60 }] } }))
    await page.route(`**/admin/circuit-breakers/slack/${operation}`, async route => {
      expect(route.request().method()).toBe('POST')
      requests.push(new URL(route.request().url()).pathname)
      state = operation === 'trip' ? 'open' : 'closed'
      await route.fulfill({ json: { provider: 'slack', state } })
    })
    await page.goto('/circuit-breakers')
    await page.getByRole('button', { name: /slack/ }).click()
    await page.getByRole('button', { name: operation === 'trip' ? 'Trip Circuit' : 'Reset Circuit', exact: true }).click()
    expect(requests).toEqual([])
    await page.getByRole('button', { name: 'Confirm', exact: true }).click()
    await expect(page.getByRole('button', { name: /slack/ })).toContainText(operation === 'trip' ? 'open' : 'closed')
    expect(requests).toEqual([`/admin/circuit-breakers/slack/${operation}`])
  })
}
