import { readFileSync } from 'node:fs'
import { test, expect } from './fixtures'

const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/retention-pagination.json', import.meta.url), 'utf8'))

test('retention empty pages continue, restart and preserve query encoding', async ({ page }) => {
  const cursors: (string | null)[] = []
  let continuationRequests = 0
  await page.route('**/v1/retention?*', route => {
    const url = new URL(route.request().url())
    const cursor = url.searchParams.get('cursor')
    expect(url.searchParams.get('limit')).toBe('100')
    expect(url.searchParams.has('namespace')).toBe(false)
    expect(url.searchParams.has('tenant')).toBe(false)
    cursors.push(cursor)
    if (cursor) expect(cursor).toBe(fixture.empty_page.next_cursor)
    if (cursor) continuationRequests++
    return route.fulfill({ json: cursor && continuationRequests > 1 ? fixture.page : fixture.empty_page })
  })
  await page.goto('/retention')
  await expect(page.getByText('No policies on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect.poll(() => continuationRequests).toBe(1)
  await expect(page.getByText('No policies on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('1 policies on this page')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
  await page.getByRole('button', { name: 'Previous page' }).click()
  await page.getByRole('button', { name: 'Previous page' }).click()
  await expect(page.getByText('No policies on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await page.getByRole('button', { name: 'Restart list' }).click()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeEnabled()
  expect(cursors).toContain(null)
  expect(cursors).toContain(fixture.empty_page.next_cursor)
})

test('retention query failures do not masquerade as an empty list', async ({ page }) => {
  await page.route('**/v1/retention?*', route => route.fulfill({ status: 503, json: { error: 'discovery unavailable' } }))
  await page.goto('/retention')
  await expect(page.getByRole('alert')).toContainText('Unable to load retention policies', { timeout: 15_000 })
  await expect(page.getByText('No retention policies on this page', { exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
})

test('credential changes restart retention discovery without carrying the previous cursor', async ({ page }) => {
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: route.request().headers().authorization, auth_method: 'api_key', role: 'operator', principal: null,
    scope: { namespace: 'default', tenant: route.request().headers().authorization?.endsWith('tenant-b-key') ? 'b' : 'a' },
  } }))
  const secondCredentialCursors: (string | null)[] = []
  await page.route('**/v1/retention?*', route => {
    const cursor = new URL(route.request().url()).searchParams.get('cursor')
    if (route.request().headers().authorization?.endsWith('tenant-b-key')) {
      secondCredentialCursors.push(cursor)
      return route.fulfill({ json: { policies: [], count: 0, next_cursor: null, examined: 0, index_migration: false } })
    }
    return route.fulfill({ json: cursor ? fixture.page : fixture.empty_page })
  })
  await page.goto('/retention')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('1 policies on this page')).toBeVisible()
  await page.evaluate(() => {
    localStorage.setItem('acteon-token', 'tenant-b-key')
    window.dispatchEvent(new Event('focus'))
  })
  await expect.poll(() => secondCredentialCursors.length).toBeGreaterThan(0)
  expect(secondCredentialCursors.every(cursor => cursor === null)).toBe(true)
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
  await expect(page.getByText('0 policies on this page')).toBeVisible()
})
