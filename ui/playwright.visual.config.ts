import { defineConfig } from '@playwright/test'
import functional from './playwright.config'

export default defineConfig({
  ...functional,
  testIgnore: [],
  testMatch: '**/*-screenshots.spec.ts',
  use: { ...functional.use, baseURL: 'http://localhost:4173' },
  webServer: {
    command: 'npm run build && npm run preview -- --host localhost --port 4173',
    url: 'http://localhost:4173',
    reuseExistingServer: false,
    timeout: 60_000,
  },
  projects: functional.projects?.filter(project => project.name === 'chromium'),
})
