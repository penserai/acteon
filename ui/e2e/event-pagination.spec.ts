import { readFileSync } from 'node:fs'
import { test, expect } from './fixtures'
const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/event-pagination.json', import.meta.url), 'utf8'))

test('events follow repeated empty pages and preserve status, then restart after transition', async ({ page }) => {
  const queries: Record<string, string>[] = []
  let continued = 0
  let transitioned = false
  await page.route('**/v1/events?*', route => {
    const params = Object.fromEntries(new URL(route.request().url()).searchParams)
    expect(params.limit).toBe('100')
    expect(params.tenant ?? params.namespace).toBeUndefined()
    queries.push(params)
    if (params.cursor) { expect(params.cursor).toBe(fixture.empty_page.next_cursor); continued++ }
    return route.fulfill({ json: transitioned ? { events: [], count: 0 } : params.cursor && continued > 1 ? fixture.page : fixture.empty_page })
  })
  await page.route('**/v1/events/event%3Aa/transition', route => {
    expect(route.request().method()).toBe('PUT')
    expect(route.request().postDataJSON()).toEqual({ to: 'resolved' })
    transitioned = true
    return route.fulfill({ json: { fingerprint: 'event:a', previous_state: 'open', new_state: 'resolved', notify: false } })
  })
  await page.goto('/events')
  await expect(page.getByRole('status')).toContainText('No events on this page. Continue')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect.poll(() => continued).toBe(1)
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('Events on this page: 1')).toBeVisible()
  await page.getByRole('button', { name: 'Previous page' }).click()
  await page.getByRole('button', { name: 'Restart list' }).click()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await page.getByLabel('Filter by state').fill('open')
  await expect.poll(() => queries.at(-1)).toEqual({ limit: '100', status: 'open' })
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect.poll(() => queries.at(-1)).toEqual({ limit: '100', status: 'open', cursor: fixture.empty_page.next_cursor })
  await page.getByText('event:a', { exact: true }).click()
  await page.getByPlaceholder('Target state (e.g. acknowledged, resolved)').fill('resolved')
  await page.getByRole('button', { name: 'Transition', exact: true }).click()
  await expect(page.getByText('Events on this page: 0')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
})

test('event failures are shown instead of empty results', async ({ page }) => {
  await page.route('**/v1/events?*', route => route.fulfill({ status: 503, json: { error: 'discovery unavailable' } }))
  await page.goto('/events')
  await expect(page.getByRole('alert')).toContainText('Unable to load events', { timeout: 15_000 })
  await expect(page.getByText('No events on this page', { exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
})

test('credential changes reset event cursors and selected rows', async ({ page }) => {
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: route.request().headers().authorization, auth_method: 'api_key', role: 'operator', principal: null,
    scope: { namespace: 'default', tenant: route.request().headers().authorization?.endsWith('tenant-b-key') ? 'b' : 'a' },
  } }))
  const cursors: (string | null)[] = []
  await page.route('**/v1/events?*', route => {
    const cursor = new URL(route.request().url()).searchParams.get('cursor')
    if (route.request().headers().authorization?.endsWith('tenant-b-key')) {
      cursors.push(cursor)
      return route.fulfill({ json: { events: [], count: 0 } })
    }
    return route.fulfill({ json: cursor ? fixture.page : fixture.empty_page })
  })
  await page.goto('/events')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('Events on this page: 1')).toBeVisible()
  await page.getByText('event:a', { exact: true }).click()
  await page.evaluate(() => { localStorage.setItem('acteon-token', 'tenant-b-key'); window.dispatchEvent(new Event('focus')) })
  await expect.poll(() => cursors.length).toBeGreaterThan(0)
  expect(cursors.every(cursor => cursor === null)).toBe(true)
  await expect(page.getByText('Events on this page: 0')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByText('Event: event:a', { exact: true })).toHaveCount(0)
})

for (const failure of [false, true]) {
  test(`alerting event pages ${failure ? 'surface failures' : 'continue without claiming a total'}`, async ({ page }) => {
    await page.route('**/v1/groups', route => route.fulfill({ json: { groups: [], total: 0 } }))
    await page.route(/\/v1\/silences(?:\?.*)?$/, route => route.fulfill({ json: { silences: [], count: 0 } }))
    await page.route('**/v1/events?*', route => {
      const params = new URL(route.request().url()).searchParams
      expect(params.get('limit')).toBe('20')
      return route.fulfill(failure ? { status: 503, json: { error: 'discovery unavailable' } } : { json: params.get('cursor') ? fixture.page : fixture.empty_page })
    })
    await page.goto('/alerting')
    if (failure) {
      await expect(page.getByRole('alert')).toContainText('Unable to load events', { timeout: 15_000 })
      await expect(page.getByText('No active events on this page.', { exact: true })).toHaveCount(0)
    } else {
      await expect(page.getByRole('status')).toContainText('No events on this page. Continue')
      await expect(page.getByRole('button', { name: 'Active events on this page' })).toContainText('0')
      await page.getByRole('button', { name: 'Next page' }).click()
      await expect(page.getByText('event:a', { exact: true })).toBeVisible()
      await expect(page.getByRole('button', { name: 'Active events on this page' })).toContainText('1')
      await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
    }
  })
}
