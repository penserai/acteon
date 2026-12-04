import { test, expect, type Page } from './fixtures'
import { readFileSync } from 'node:fs'

const fixture = JSON.parse(readFileSync(new URL('../../clients/contract-fixtures/quotas.json', import.meta.url), 'utf8'))

async function setupQuotas(page: Page, initial: Record<string, unknown> | null = null) {
  await page.route('https://fonts.googleapis.com/**', route => route.fulfill({ contentType: 'text/css', body: '' }))
  await page.route('https://fonts.gstatic.com/**', route => route.abort())
  await page.addInitScript(() => localStorage.setItem('acteon-token', 'browser-key'))
  await page.route('**/v1/auth/identity', route => route.fulfill({ json: {
    credential_id: 'browser', auth_method: 'api_key', role: 'operator',
    scope: { namespace: 'prod', tenant: 'acme' }, principal: null,
  } }))
  await page.route('**/v1/stream', route => route.fulfill({ contentType: 'text/event-stream', body: ': ready\n\n' }))
  let policy = initial
  const writes: unknown[] = []
  await page.route(/\/v1\/quotas(?:\?|$)/, async route => {
    if (route.request().method() === 'POST') {
      const body = route.request().postDataJSON()
      writes.push(body)
      policy = { ...body, id: 'quota-1', namespace: 'prod', tenant: 'acme', created_at: '2026-12-02T00:00:00Z', updated_at: '2026-12-02T00:00:00Z' }
      await route.fulfill({ status: 201, json: policy })
    } else {
      await route.fulfill({ json: { quotas: policy ? [policy] : [], count: policy ? 1 : 0 } })
    }
  })
  await page.route('**/v1/quotas/quota-1', async route => {
    if (route.request().method() === 'PUT') {
      const body = route.request().postDataJSON()
      writes.push(body)
      policy = { ...policy, ...body }
    }
    await route.fulfill({ json: policy })
  })
  await page.route('**/v1/quotas/quota-1/usage', route => route.fulfill({ json: { used: 0, limit: policy?.max_actions, remaining: policy?.max_actions, resets_at: '2026-12-03T00:00:00Z' } }))
  return { writes }
}

test('disabled quota creation and edits retain all requested fields', async ({ page }) => {
  const { writes } = await setupQuotas(page)
  await page.goto('/quotas')
  await page.getByRole('button', { name: 'Create Quota', exact: true }).click()
  let dialog = page.getByRole('dialog', { name: 'Create Quota' })
  await dialog.getByLabel('Max Actions *', { exact: true }).fill('42')
  await dialog.getByLabel('Per-Principal Counter', { exact: true }).selectOption('true')
  await dialog.getByLabel('Status', { exact: true }).selectOption('false')
  await dialog.getByLabel('Description', { exact: true }).fill('Disabled quota')
  await dialog.getByLabel('Labels (key=value, one per line)', { exact: true }).fill('team=ops')
  await dialog.getByRole('button', { name: 'Create', exact: true }).click()
  await expect(page.getByRole('table').getByText('Disabled', { exact: true })).toBeVisible()
  expect(writes).toEqual([fixture.create])

  await page.getByRole('button', { name: 'Edit', exact: true }).click()
  dialog = page.getByRole('dialog', { name: 'Edit Quota' })
  await expect(dialog.getByLabel('Max Actions *', { exact: true })).toHaveValue('42')
  await expect(dialog.getByLabel('Principal (caller id, optional)', { exact: true })).toBeDisabled()
  await expect(dialog.getByLabel('Per-Principal Counter', { exact: true })).toHaveValue('true')
  await expect(dialog.getByLabel('Labels (key=value, one per line)', { exact: true })).toHaveValue('team=ops')
  await dialog.getByLabel('Max Actions *', { exact: true }).fill('84')
  await dialog.getByLabel('Window *', { exact: true }).selectOption('hourly')
  await dialog.getByLabel('Overage Behavior *', { exact: true }).selectOption('warn')
  await dialog.getByLabel('Status', { exact: true }).selectOption('true')
  await dialog.getByLabel('Per-Principal Counter', { exact: true }).selectOption('false')
  await dialog.getByLabel('Description', { exact: true }).fill('')
  await dialog.getByLabel('Labels (key=value, one per line)', { exact: true }).fill('')
  await dialog.getByRole('button', { name: 'Update', exact: true }).click()
  await expect(page.getByRole('table').getByText('Enabled', { exact: true })).toBeVisible()
  expect(writes).toEqual([fixture.create, fixture.update])
  await page.getByRole('button', { name: 'Edit', exact: true }).click()
  dialog = page.getByRole('dialog', { name: 'Edit Quota' })
  await expect(dialog.getByLabel('Max Actions *', { exact: true })).toHaveValue('84')
  await expect(dialog.getByLabel('Description', { exact: true })).toHaveValue('')
  await expect(dialog.getByLabel('Labels (key=value, one per line)', { exact: true })).toHaveValue('')
})

test('cancelled quota creation reopens with fresh defaults', async ({ page }) => {
  const { writes } = await setupQuotas(page)
  await page.goto('/quotas')
  await page.getByRole('button', { name: 'Create Quota', exact: true }).click()
  let dialog = page.getByRole('dialog', { name: 'Create Quota' })
  await dialog.getByLabel('Max Actions *', { exact: true }).fill('42')
  await dialog.getByLabel('Status', { exact: true }).selectOption('false')
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
  await expect(dialog).not.toBeVisible()

  await page.getByRole('button', { name: 'Create Quota', exact: true }).click()
  dialog = page.getByRole('dialog', { name: 'Create Quota' })
  await expect(dialog.getByLabel('Max Actions *', { exact: true })).toHaveValue('1000')
  await expect(dialog.getByLabel('Status', { exact: true })).toHaveValue('true')
  expect(writes).toEqual([])
})


for (const entry of fixture.structured) {
  test(`custom window and ${entry.native_create.overage_behavior} survive editing`, async ({ page }) => {
    const { writes } = await setupQuotas(page, { ...entry.wire_response, id: 'quota-1' })
    await page.goto('/quotas')
    await expect(page.getByRole('table').getByText('120s', { exact: true })).toBeVisible()
    await page.getByRole('button', { name: 'Edit', exact: true }).click()
    const dialog = page.getByRole('dialog', { name: 'Edit Quota' })
    await expect(dialog.getByLabel('Window *', { exact: true })).toHaveValue('custom')
    await expect(dialog.getByLabel('Window seconds *', { exact: true })).toHaveValue('120')
    const isDegrade = entry.native_create.overage_behavior.startsWith('degrade:')
    const target = dialog.getByLabel(isDegrade ? 'Fallback provider *' : 'Notification target *', { exact: true })
    const targetValue = entry.native_create.overage_behavior.slice(isDegrade ? 8 : 7)
    await expect(target).toHaveValue(targetValue)
    await target.fill('')
    await expect(dialog.getByRole('button', { name: 'Update', exact: true })).toBeDisabled()
    await target.fill(targetValue)
    await dialog.getByRole('button', { name: 'Update', exact: true }).click()
    await expect(dialog).not.toBeVisible()
    expect(writes).toEqual([entry.wire_create])
  })
}
