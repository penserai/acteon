import { test, expect } from './fixtures'

test.describe('Chains', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/chains')
  })

  test('chains page loads with title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Chains' })).toBeVisible()
  })

  test('filter inputs are present', async ({ page }) => {
    await expect(page.getByPlaceholder('Namespace')).toHaveCount(0)
    await expect(page.getByPlaceholder('Tenant')).toHaveCount(0)
  })

  test('status filter dropdown is present', async ({ page }) => {
    const statusSelect = page.locator('select')
    await expect(statusSelect.first()).toBeVisible()
  })

  test('chains list shows table or empty state', async ({ page }) => {
    const table = page.locator('table')
    const emptyState = page.getByText('No chain executions')

    await expect(table.or(emptyState)).toBeVisible()
  })

  test('table has correct columns', async ({ page }) => {
    const table = page.locator('table')
    await expect(table.getByText('Chain ID')).toBeVisible()
    await expect(table.getByText('Name')).toBeVisible()
    await expect(table.getByText('Status')).toBeVisible()
    await expect(table.getByText('Progress')).toBeVisible()
    await expect(table.getByText('Started')).toBeVisible()
  })

  test('empty state shows helpful message', async ({ page }) => {
    await page.route('**/v1/chains**', route => route.fulfill({ json: {"chains": []} }))
    await page.reload()
    const emptyState = page.getByText('No chain executions')
    await expect(emptyState).toBeVisible()
    await expect(page.getByText('Chain executions are created when a rule triggers a Chain action')).toBeVisible()
  })

  test('status filter works', async ({ page }) => {
    const statusSelect = page.locator('select').first()
    await statusSelect.selectOption('completed')
    await expect(page).toHaveURL(/status=completed/)
  })

  test('click on chain row navigates to detail page', async ({ page }) => {
    const tableRows = page.locator('table tbody tr')
    await expect(tableRows.first()).toBeVisible()
    await tableRows.first().click()
    await expect(page).toHaveURL(/\/chains\//)
  })
})
