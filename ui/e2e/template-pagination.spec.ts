import { readFileSync } from 'node:fs'
import { test, expect } from './fixtures'
const fixtures = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/template-pagination.json', import.meta.url), 'utf8'))

for (const family of ['templates', 'profiles']) {
  const label = family === 'templates' ? 'Templates' : 'Profiles'
  const endpoint = family === 'templates' ? '/v1/templates' : '/v1/templates/profiles'
  const fixture = fixtures[family]

  test(`${family} continue repeated empty pages, restart and reset after deletion`, async ({ page }) => {
    let continued = 0
    let deleted = false
    await page.route(/\/v1\/templates(?:\?.*)?$/, route => route.fulfill({ json: fixtures.templates.empty_page }))
    await page.route(new RegExp(endpoint + '(?:\\?.*)?$'), route => {
      const query = new URL(route.request().url()).searchParams
      expect(query.get('limit')).toBe('100')
      expect(query.has('tenant') || query.has('namespace')).toBe(false)
      const cursor = query.get('cursor')
      if (cursor) { expect(cursor).toBe(fixture.empty_page.next_cursor); continued++ }
      return route.fulfill({ json: deleted ? { ...fixture.page, [family]: [], count: 0 } : cursor && continued > 1 ? fixture.page : fixture.empty_page })
    })
    await page.route(`**${endpoint}/${family}-a`, route => {
      expect(route.request().method()).toBe('DELETE')
      deleted = true
      return route.fulfill({ status: 204 })
    })
    await page.goto('/templates')
    if (family === 'profiles') await page.getByRole('tab', { name: 'Profiles', exact: true }).click()
    await expect(page.getByRole('status')).toContainText(`No ${family} on this page. Continue`)
    await page.getByRole('button', { name: 'Next page' }).click()
    await expect.poll(() => continued).toBe(1)
    await page.getByRole('button', { name: 'Next page' }).click()
    await expect(page.getByText(`${label} on this page: 1`)).toBeVisible()
    await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
    await page.getByRole('button', { name: 'Previous page' }).click()
    await page.getByRole('button', { name: 'Previous page' }).click()
    await expect(page.getByRole('status')).toContainText(`No ${family} on this page. Continue`)
    await page.getByRole('button', { name: 'Next page' }).click()
    await page.getByRole('button', { name: 'Restart list' }).click()
    await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
    await page.getByRole('button', { name: 'Next page' }).click()
    await page.getByRole('button', { name: family === 'templates' ? 'Delete template' : 'Delete profile', exact: true }).click()
    await page.getByRole('dialog').getByRole('button', { name: 'Delete', exact: true }).click()
    await expect(page.getByText(`${label} on this page: 0`)).toBeVisible()
    await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  })

  test(`${family} show discovery failures instead of empty results`, async ({ page }) => {
    await page.route(/\/v1\/templates(?:\?.*)?$/, route => route.fulfill({ json: fixtures.templates.empty_page }))
    await page.route(new RegExp(endpoint + '(?:\\?.*)?$'), route => route.fulfill({ status: 503, json: { error: 'discovery unavailable' } }))
    await page.goto('/templates')
    if (family === 'profiles') await page.getByRole('tab', { name: 'Profiles', exact: true }).click()
    await expect(page.getByRole('alert')).toContainText(`Unable to load ${family}`, { timeout: 15_000 })
    await expect(page.getByText(`No ${family} on this page`, { exact: true })).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled()
  })
}

test('template credential changes reset discovery and clear prior rows', async ({ page }) => {
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: route.request().headers().authorization, auth_method: 'api_key', role: 'operator', principal: null,
    scope: { namespace: 'default', tenant: route.request().headers().authorization?.endsWith('tenant-b-key') ? 'b' : 'a' },
  } }))
  const cursors: (string | null)[] = []
  await page.route(/\/v1\/templates(?:\?.*)?$/, route => {
    const cursor = new URL(route.request().url()).searchParams.get('cursor')
    if (route.request().headers().authorization?.endsWith('tenant-b-key')) {
      cursors.push(cursor)
      return route.fulfill({ json: { templates: [], count: 0 } })
    }
    return route.fulfill({ json: fixtures.templates[cursor ? 'page' : 'empty_page'] })
  })
  await page.goto('/templates')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.getByText('Templates on this page: 1')).toBeVisible()
  await page.evaluate(() => {
    localStorage.setItem('acteon-token', 'tenant-b-key')
    window.dispatchEvent(new Event('focus'))
  })
  await expect.poll(() => cursors.length).toBeGreaterThan(0)
  expect(cursors.every(cursor => cursor === null)).toBe(true)
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByText('Templates on this page: 0')).toBeVisible()
  await expect(page.getByText('templates-a', { exact: true })).toHaveCount(0)
})

test('playground discovers later profiles and keeps typed selection across pages', async ({ page }) => {
  await page.route(/\/v1\/templates(?:\?.*)?$/, route => route.fulfill({ json: fixtures.templates.empty_page }))
  await page.route(/\/v1\/templates\/profiles(?:\?.*)?$/, route => {
    const cursor = new URL(route.request().url()).searchParams.get('cursor')
    return route.fulfill({ json: fixtures.profiles[cursor ? 'page' : 'empty_page'] })
  })
  await page.route('**/v1/templates/render', route => {
    expect(route.request().postDataJSON().profile).toBe('profiles-a')
    return route.fulfill({ json: { rendered: { body: 'Hello Jane Doe' } } })
  })
  await page.goto('/templates')
  await page.getByRole('tab', { name: 'Playground', exact: true }).click()
  await page.getByLabel('Profile', { exact: true }).fill('profiles-a')
  await page.getByRole('button', { name: 'Next page' }).click()
  await expect(page.locator('#playground-profiles option')).toHaveAttribute('value', 'profiles-a')
  await page.getByRole('button', { name: 'Previous page' }).click()
  await expect(page.getByLabel('Profile', { exact: true })).toHaveValue('profiles-a')
  await page.getByRole('button', { name: 'Render Preview', exact: true }).click()
  await expect(page.getByRole('list', { name: 'Rendered fields' })).toContainText('Hello Jane Doe')
})
