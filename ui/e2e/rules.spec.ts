import { test, expect } from './fixtures'
import { configFixture } from './api-data'

test.describe('Rules', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/rules')
  })

  test('rules page loads with table or empty state', async ({ page }) => {
    // Either the DataTable or empty state should be visible
    const table = page.locator('table')
    const emptyTitle = page.getByText('No rules loaded')

    await expect(table.or(emptyTitle)).toBeVisible()
  })

  test('page header shows Rules title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Rules' })).toBeVisible()
  })

  test('reload rules button is present', async ({ page }) => {
    await expect(page.getByRole('button', { name: /Reload Rules/i })).toBeVisible()
  })

  test('search input is present and functional', async ({ page }) => {
    const searchInput = page.getByPlaceholder('Search rules...')
    await expect(searchInput).toBeVisible()
    await searchInput.fill('test-rule')
    // Should not crash
    await expect(page.locator('body')).toBeVisible()
  })

  test('filter dropdowns are present', async ({ page }) => {
    // Action type filter
    const actionSelect = page.locator('select').first()
    await expect(actionSelect).toBeVisible()
  })

  test('table columns are present', async ({ page }) => {
    const table = page.locator('table')
    await expect(table.getByText('Pri')).toBeVisible()
    await expect(table.getByText('Name')).toBeVisible()
    await expect(table.getByText('Description')).toBeVisible()
    await expect(table.getByText('Enabled')).toBeVisible()
  })

  test('empty state shows correct message', async ({ page }) => {
    await page.route('**/v1/rules**', route => route.fulfill({ json: [] }))
    await page.reload()
    const emptyState = page.getByText('No rules loaded')
    await expect(emptyState).toBeVisible()
    await expect(page.getByText('Add YAML rule files')).toBeVisible()
  })

  test('reload rules button triggers reload', async ({ page }) => {
    const requests: unknown[] = []
    await page.route('**/v1/rules/reload', async route => {
      expect(route.request().method()).toBe('POST')
      requests.push(JSON.parse(route.request().postData() ?? 'null'))
      await route.fulfill({ json: { reloaded: 1, directory: '/etc/acteon/rules' } })
    })
    const reloadBtn = page.getByRole('button', { name: /Reload Rules/i })
    await reloadBtn.click()
    await expect(page.getByText('Rules reloaded', { exact: true })).toBeVisible()
    expect(requests).toEqual([{ directory: '/etc/acteon/rules' }])
  })
})


test('reload without a configured directory explains the missing configuration', async ({ page }) => {
  await page.route('**/admin/config', route => route.fulfill({ json: configFixture }))
  const requests: string[] = []
  page.on('request', request => { if (request.url().endsWith('/v1/rules/reload')) requests.push(request.url()) })
  await page.goto('/rules')
  await page.getByRole('button', { name: 'Reload Rules', exact: true }).click()
  await expect(page.getByRole('alert')).toContainText('No rule directory configured')
  expect(requests).toEqual([])
})
