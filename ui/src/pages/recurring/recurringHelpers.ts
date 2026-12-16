export const CRON_PRESETS = [
  { value: '', label: 'Custom' },
  { value: '0 * * * *', label: 'Every hour' },
  { value: '0 9 * * *', label: 'Daily at 9:00 AM' },
  { value: '0 9 * * 1', label: 'Weekly on Monday at 9:00 AM' },
  { value: '0 9 1 * *', label: 'Monthly on the 1st at 9:00 AM' },
  { value: '*/5 * * * *', label: 'Every 5 minutes' },
  { value: '0 9 * * 1-5', label: 'Weekdays at 9:00 AM' },
  { value: '0 9-17 * * 1-5', label: 'Business hours (9-17, weekdays)' },
]

export const TIMEZONE_OPTIONS = [
  { value: 'UTC', label: 'UTC' },
  { value: 'US/Eastern', label: 'US/Eastern' },
  { value: 'US/Central', label: 'US/Central' },
  { value: 'US/Mountain', label: 'US/Mountain' },
  { value: 'US/Pacific', label: 'US/Pacific' },
  { value: 'Europe/London', label: 'Europe/London' },
  { value: 'Europe/Paris', label: 'Europe/Paris' },
  { value: 'Europe/Berlin', label: 'Europe/Berlin' },
  { value: 'Asia/Tokyo', label: 'Asia/Tokyo' },
  { value: 'Asia/Shanghai', label: 'Asia/Shanghai' },
  { value: 'Asia/Kolkata', label: 'Asia/Kolkata' },
  { value: 'Australia/Sydney', label: 'Australia/Sydney' },
]

export function describeCron(expr: string): string {
  const parts = expr.trim().split(/\s+/)
  if (parts.length < 5) return ''

  const [minute, hour, dom, month, dow] = parts

  const preset = CRON_PRESETS.find((p) => p.value === expr)
  if (preset && preset.value) return preset.label

  const isEvery = (v: string) => v === '*'
  const isStep = (v: string) => v.startsWith('*/')

  if (isStep(minute) && isEvery(hour) && isEvery(dom) && isEvery(month) && isEvery(dow)) {
    return `Every ${minute.slice(2)} minutes`
  }
  if (!isEvery(minute) && isEvery(hour) && isEvery(dom) && isEvery(month) && isEvery(dow)) {
    return `Every hour at minute ${minute}`
  }
  if (!isEvery(minute) && !isEvery(hour) && isEvery(dom) && isEvery(month) && isEvery(dow)) {
    return `Every day at ${hour}:${minute.padStart(2, '0')}`
  }
  if (!isEvery(minute) && !isEvery(hour) && isEvery(dom) && isEvery(month) && dow === '1') {
    return `Every Monday at ${hour}:${minute.padStart(2, '0')}`
  }
  if (!isEvery(minute) && !isEvery(hour) && isEvery(dom) && isEvery(month) && dow === '1-5') {
    return `Weekdays at ${hour}:${minute.padStart(2, '0')}`
  }
  if (!isEvery(minute) && !isEvery(hour) && dom === '1' && isEvery(month) && isEvery(dow)) {
    return `Monthly on the 1st at ${hour}:${minute.padStart(2, '0')}`
  }

  return expr
}

export function statusVariant(enabled: boolean, nextExecution: string | null): 'success' | 'warning' | 'neutral' {
  if (!enabled) return 'warning'
  if (!nextExecution) return 'neutral'
  return 'success'
}

export function statusLabel(enabled: boolean, nextExecution: string | null): string {
  if (!enabled) return 'Paused'
  if (!nextExecution) return 'Completed'
  return 'Active'
}
