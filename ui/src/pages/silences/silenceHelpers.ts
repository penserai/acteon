import type { SilenceMatchOp } from '../../types'

export const OP_LABEL: Record<SilenceMatchOp, string> = {
  equal: '=',
  not_equal: '!=',
  regex: '=~',
  not_regex: '!~',
}

export const OP_OPTIONS: { value: SilenceMatchOp; label: string }[] = [
  { value: 'equal', label: 'equals (=)' },
  { value: 'not_equal', label: 'not equals (!=)' },
  { value: 'regex', label: 'regex (=~)' },
  { value: 'not_regex', label: 'not regex (!~)' },
]

export const DURATION_PRESETS: { value: number; label: string }[] = [
  { value: 15 * 60, label: '15 minutes' },
  { value: 60 * 60, label: '1 hour' },
  { value: 2 * 60 * 60, label: '2 hours' },
  { value: 4 * 60 * 60, label: '4 hours' },
  { value: 8 * 60 * 60, label: '8 hours' },
  { value: 24 * 60 * 60, label: '1 day' },
  { value: 7 * 24 * 60 * 60, label: '1 week' },
]
