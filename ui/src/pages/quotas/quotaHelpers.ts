import { capitalize } from '../../lib/format'
import type { OverageBehavior, QuotaWindow } from '../../types'

export type WindowChoice = Exclude<QuotaWindow, object> | 'custom'
export type BehaviorChoice = 'block' | 'warn' | 'degrade' | 'notify'

export const WINDOW_OPTIONS: { value: WindowChoice; label: string }[] = [
  { value: 'hourly', label: 'Hourly' },
  { value: 'daily', label: 'Daily' },
  { value: 'weekly', label: 'Weekly' },
  { value: 'monthly', label: 'Monthly' },
  { value: 'custom', label: 'Custom seconds' },
]

export const BEHAVIOR_OPTIONS: { value: BehaviorChoice; label: string }[] = [
  { value: 'block', label: 'Block' },
  { value: 'warn', label: 'Warn' },
  { value: 'degrade', label: 'Degrade' },
  { value: 'notify', label: 'Notify' },
]

export function windowLabel(window: QuotaWindow | undefined): string {
  if (!window) return ''
  return typeof window === 'string' ? capitalize(window) : `${window.custom.seconds}s`
}

export function behaviorChoice(behavior: OverageBehavior): BehaviorChoice {
  return typeof behavior === 'string' ? behavior : 'degrade' in behavior ? 'degrade' : 'notify'
}

export function behaviorLabel(behavior: OverageBehavior): string {
  if (typeof behavior === 'string') return capitalize(behavior)
  return 'degrade' in behavior
    ? `Degrade: ${behavior.degrade.fallback_provider}`
    : `Notify: ${behavior.notify.target}`
}

export function behaviorVariant(behavior: OverageBehavior): 'error' | 'warning' | 'info' | 'neutral' {
  switch (behaviorChoice(behavior)) {
    case 'block': return 'error'
    case 'warn': return 'warning'
    case 'degrade': return 'info'
    case 'notify': return 'neutral'
  }
}
