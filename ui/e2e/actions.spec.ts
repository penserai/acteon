import { test, expect } from './fixtures'

test.describe('Actions / Audit Trail', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/audit')
  })

  test('audit page loads with title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Audit Trail' })).toBeVisible()
  })

  test('filter controls are present', async ({ page }) => {
    await expect(page.getByPlaceholder('Search by ID...')).toBeVisible()
    await expect(page.getByPlaceholder('Namespace')).toHaveCount(0)
    await expect(page.getByPlaceholder('Tenant')).toHaveCount(0)
    // Outcome select
    await expect(page.locator('select').first()).toBeVisible()
  })

  test('table renders with correct columns or shows empty state', async ({ page }) => {
    const table = page.locator('table')
    const emptyState = page.getByText('No audit records')

    await expect(table.or(emptyState)).toBeVisible()

    const thead = table.locator('thead')
    await expect(thead.getByText('Action ID')).toBeVisible()
    await expect(thead.getByText('Namespace')).toBeVisible()
    await expect(thead.getByText('Tenant')).toBeVisible()
    await expect(thead.getByText('Type')).toBeVisible()
    await expect(thead.getByText('Verdict')).toBeVisible()
    await expect(thead.getByText('Outcome')).toBeVisible()
    await expect(thead.getByText('Duration')).toBeVisible()
  })

  test('empty state shows correct message', async ({ page }) => {
    await page.route('**/v1/audit**', route => route.fulfill({ json: {"records": [], "total": 0, "limit": 50, "offset": 0} }))
    await page.reload()
    const emptyState = page.getByText('No audit records')
    await expect(emptyState).toBeVisible()
    await expect(page.getByText('Actions are recorded when audit is enabled')).toBeVisible()
  })

  test('filter by outcome works', async ({ page }) => {
    const outcomeSelect = page.locator('select').first()
    // The option value is the snake_case string the server actually stores
    // (e.g. `executed`); a PascalCase value would silently match nothing.
    await outcomeSelect.selectOption('executed')
    await expect(page).toHaveURL(/outcome=executed/)
  })

  test('namespace filter is not editable', async ({ page }) => {
    const nsInput = page.getByPlaceholder('Namespace')

    await expect(nsInput).toHaveCount(0)
  })

  test('click on row opens detail drawer', async ({ page }) => {
    const tableRows = page.locator('table tbody tr')
    await expect(tableRows.first()).toBeVisible()
    await tableRows.first().click()
    // Drawer should open with tabs
    await expect(page.getByRole('dialog')).toBeVisible()
    await expect(page.getByText('Overview')).toBeVisible()
    await expect(page.getByText('Payload')).toBeVisible()
  })

  test('detail drawer has replay button when open', async ({ page }) => {
    const tableRows = page.locator('table tbody tr')
    await expect(tableRows.first()).toBeVisible()
    await tableRows.first().click()
    await expect(page.getByRole('button', { name: /Replay/i })).toBeVisible()
  })
})
