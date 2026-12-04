import { readFileSync } from 'node:fs'
import { test, expect } from './fixtures'

const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/quota-pagination.json', import.meta.url), 'utf8'))

test('quota empty pages continue, restart and preserve query encoding', async ({ page }) => {
  const cursors: (string | null)[] = []
  let continuationRequests = 0
  await page.route('**/v1/quotas?*', route => {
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
  await page.goto('/quotas')
  await expect(page.getByText('No matching quotas on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect.poll(() => continuationRequests).toBe(1)
  await expect(page.getByText('No matching quotas on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('Quotas on this page: 1')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
  await page.getByRole('button', { name: 'Previous page' }).click()
  await page.getByRole('button', { name: 'Previous page' }).click()
  await expect(page.getByText('No matching quotas on this page. Continue to the next page.')).toBeVisible()
  await page.getByRole('button', { name: 'Next page' }).click()
  await page.getByRole('button', { name: 'Restart list' }).click()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeEnabled()
  expect(cursors).toContain(null)
  expect(cursors).toContain(fixture.empty_page.next_cursor)
})

test('quota query failures do not masquerade as an empty list', async ({ page }) => {
  await page.route('**/v1/quotas?*', route => route.fulfill({ status: 503, json: { error: 'discovery unavailable' } }))
  await page.goto('/quotas')
  await expect(page.getByRole('alert')).toContainText('Unable to load quotas', { timeout: 15_000 })
  await expect(page.getByText('No quotas on this page', { exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
})

test('credential changes restart quota discovery without carrying the previous cursor', async ({ page }) => {
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: route.request().headers().authorization, auth_method: 'api_key', role: 'operator', principal: null,
    scope: { namespace: 'default', tenant: route.request().headers().authorization?.endsWith('tenant-b-key') ? 'b' : 'a' },
  } }))
  const secondCredentialCursors: (string | null)[] = []
  await page.route('**/v1/quotas?*', route => {
    const cursor = new URL(route.request().url()).searchParams.get('cursor')
    if (route.request().headers().authorization?.endsWith('tenant-b-key')) {
      secondCredentialCursors.push(cursor)
      return route.fulfill({ json: { quotas: [], count: 0, next_cursor: null, examined: 0, index_migration: false } })
    }
    return route.fulfill({ json: cursor ? fixture.page : fixture.empty_page })
  })
  await page.goto('/quotas')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('Quotas on this page: 1')).toBeVisible()
  await page.evaluate(() => {
    localStorage.setItem('acteon-token', 'tenant-b-key')
    window.dispatchEvent(new Event('focus'))
  })
  await expect.poll(() => secondCredentialCursors.length).toBeGreaterThan(0)
  expect(secondCredentialCursors.every(cursor => cursor === null)).toBe(true)
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
  await expect(page.getByText('Quotas on this page: 0')).toBeVisible()
})

test('changing quota filters resets continuation and subsequent pages preserve both filters', async ({ page }) => {
  const requests: Record<string, string>[] = []
  await page.route('**/v1/quotas?*', route => {
    const params = Object.fromEntries(new URL(route.request().url()).searchParams)
    requests.push(params)
    return route.fulfill({ json: params.cursor ? fixture.page : fixture.empty_page })
  })
  await page.goto('/quotas')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeEnabled()
  await page.getByPlaceholder('Provider (or `generic`)').fill('email')
  await expect.poll(() => requests.at(-1)).toEqual({ limit: '100', provider: 'email' })
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await page.getByPlaceholder('Principal (or `any`)').fill('alice')
  await expect.poll(() => requests.at(-1)).toEqual({ limit: '100', provider: 'email', principal: 'alice' })
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect.poll(() => requests.at(-1)).toEqual({ limit: '100', provider: 'email', principal: 'alice', cursor: fixture.empty_page.next_cursor })
  await page.getByPlaceholder('Provider (or `generic`)').fill('generic')
  await expect.poll(() => requests.at(-1)).toEqual({ limit: '100', provider: 'generic', principal: 'alice' })
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
})
