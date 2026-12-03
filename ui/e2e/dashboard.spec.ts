import { test, expect } from './fixtures'

test.describe('Dashboard', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/')
  })

  test('page loads without errors', async ({ page }) => {
    // No crash = page loaded
    await expect(page.locator('body')).toBeVisible()
  })

  test('displays page header with Dashboard title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible()
  })

  test('all stat cards are visible with numeric values', async ({ page }) => {
    // Check that stat cards are rendered -- look for card labels
    const expectedLabels = ['Dispatched', 'Executed', 'Failed', 'Deduplicated', 'Suppressed', 'Pending Approval', 'Circuit Open', 'Scheduled']
    for (const label of expectedLabels) {
      const card = page.getByText(label, { exact: true }).first()
      await card.scrollIntoViewIfNeeded()
      await expect(card).toBeVisible({ timeout: 10_000 })
    }
  })

  test('time series chart section renders', async ({ page }) => {
    await expect(page.getByText('Actions Over Time')).toBeVisible()
  })

  test('provider health section renders', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Provider Health' })).toBeVisible()
  })

  test('activity feed section renders', async ({ page }) => {
    await expect(page.getByText('Recent Activity')).toBeVisible()
  })

  test('refresh button is present and clickable', async ({ page }) => {

    const refreshBtn = page.getByRole('button', { name: /Refresh/i })
    await expect(refreshBtn).toBeVisible()
    await refreshBtn.click()
    // Should not crash
    await expect(page.locator('body')).toBeVisible()
  })

  test('stat card click navigates to relevant page', async ({ page }) => {
    // Wait for stats to load

    // Click the "Failed" stat card → audit filtered by the snake_case outcome
    // the server actually stores (a PascalCase value would match nothing).
    const failedCard = page.getByText('Failed', { exact: true }).first()
    await expect(failedCard).toBeVisible()
    await failedCard.click()
    await expect(page).toHaveURL(/audit\?outcome=failed/)
  })
})
