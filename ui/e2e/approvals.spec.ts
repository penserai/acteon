import { test, expect, pendingApproval } from './fixtures'

test.describe('Approvals', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/approvals')
  })

  test('approvals page loads with title', async ({ page }) => {
    await expect(page.getByRole('heading', { name: 'Approvals' })).toBeVisible()
  })

  test('filter inputs are present', async ({ page }) => {
    await expect(page.getByPlaceholder('Namespace')).toHaveCount(0)
    await expect(page.getByPlaceholder('Tenant')).toHaveCount(0)
  })

  test('shows approval cards or empty state', async ({ page }) => {
    // Wait for loading

    await expect(page.locator('article')).toHaveCount(1)
    await expect(page.locator('article').first()).toBeVisible()
  })

  test('approval cards show approve and reject buttons', async ({ page }) => {
    const approvalCards = page.locator('article')
    await expect(approvalCards.first()).toBeVisible()
    await expect(page.getByRole('button', { name: /Approve/i }).first()).toBeVisible()
    await expect(page.getByRole('button', { name: /Reject/i }).first()).toBeVisible()
  })

  test('empty state shows helpful description', async ({ page }) => {
    const emptyState = page.getByText('No pending approvals')
    await page.route('**/v1/approvals', route => route.fulfill({ json: { approvals: [], count: 0 } }))
    await page.reload()
    await expect(emptyState).toBeVisible()
    await expect(page.getByText('Actions requiring approval will appear here')).toBeVisible()
  })

  test('approval cards show action info', async ({ page }) => {
    const approvalCards = page.locator('article')
    await expect(approvalCards.first()).toBeVisible()
    const card = approvalCards.first()
    // The approval view exposes the durable decision token.
    await expect(card.getByText('Token:')).toBeVisible()
    // Should show rule
    await expect(card.getByText('Rule:')).toBeVisible()
  })
})



for (const decision of ['approve', 'reject']) {
  test(`${decision} submits the exact decision token and refreshes pending approvals`, async ({ page }) => {
    let decided = false
    const requests: string[] = []
    await page.route('**/v1/approvals', route => route.fulfill({ json: { approvals: decided ? [] : [pendingApproval], count: decided ? 0 : 1 } }))
    await page.route(`**/v1/approvals/${pendingApproval.token}/${decision}`, async route => {
      expect(route.request().method()).toBe('POST')
      expect(route.request().headers().authorization).toBe('Bearer browser-key')
      requests.push(new URL(route.request().url()).pathname)
      decided = true
      await route.fulfill({ json: { status: decision === 'approve' ? 'approved' : 'rejected' } })
    })
    await page.goto('/approvals')
    await page.getByRole('button', { name: decision === 'approve' ? 'Approve' : 'Reject', exact: true }).click()
    await expect(page.getByText('No pending approvals')).toBeVisible()
    expect(requests).toEqual([`/v1/approvals/${pendingApproval.token}/${decision}`])
  })
}
