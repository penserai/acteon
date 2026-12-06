import type {
  ChainDefinition,
  ChainStepConfig,
  BranchCondition,
  ParallelSubStepConfig,
} from '../../types'

// ---- Types ----

export type StepType = 'provider' | 'sub_chain' | 'parallel'

export interface ParallelSubStep {
  name: string
  provider: string
  action_type: string
  payload_template_json: string
  on_failure: string
}

export interface StepDraft {
  name: string
  type: StepType
  // Provider step fields
  provider: string
  action_type: string
  payload_template_json: string
  on_failure: string
  delay_seconds: string
  branches: BranchCondition[]
  default_next: string
  // Sub-chain step fields
  sub_chain: string
  // Parallel step fields
  parallel_join: string
  parallel_failure: string
  parallel_timeout: string
  parallel_concurrency: string
  parallel_sub_steps: ParallelSubStep[]
}

// ---- Helpers ----

export function newStepDraft(type: StepType = 'provider'): StepDraft {
  return {
    name: '',
    type,
    provider: '',
    action_type: '',
    payload_template_json: '{}',
    on_failure: '',
    delay_seconds: '',
    branches: [],
    default_next: '',
    sub_chain: '',
    parallel_join: 'All',
    parallel_failure: 'FailFast',
    parallel_timeout: '',
    parallel_concurrency: '',
    parallel_sub_steps: [],
  }
}

export function newSubStep(): ParallelSubStep {
  return { name: '', provider: '', action_type: '', payload_template_json: '{}', on_failure: '' }
}

export function draftToConfig(d: StepDraft): ChainStepConfig {
  if (d.type === 'sub_chain') {
    return {
      name: d.name,
      provider: '',
      action_type: '',
      payload_template: {},
      branches: [],
      sub_chain: d.sub_chain || undefined,
    }
  }
  if (d.type === 'parallel') {
    let payload: Record<string, unknown> = {}
    try { payload = JSON.parse(d.payload_template_json) } catch { /* ignore */ }
    return {
      name: d.name,
      provider: '',
      action_type: '',
      payload_template: payload,
      branches: [],
      parallel: {
        steps: d.parallel_sub_steps.map((s) => {
          let sPayload: Record<string, unknown> = {}
          try { sPayload = JSON.parse(s.payload_template_json) } catch { /* ignore */ }
          return {
            name: s.name,
            provider: s.provider,
            action_type: s.action_type,
            payload_template: sPayload,
            on_failure: s.on_failure || undefined,
            branches: [],
          }
        }),
        join: d.parallel_join || 'All',
        on_failure: d.parallel_failure || 'FailFast',
        timeout_seconds: d.parallel_timeout ? Number(d.parallel_timeout) : undefined,
        max_concurrency: d.parallel_concurrency ? Number(d.parallel_concurrency) : undefined,
      },
    }
  }
  // provider
  let payload: Record<string, unknown> = {}
  try { payload = JSON.parse(d.payload_template_json) } catch { /* ignore */ }
  return {
    name: d.name,
    provider: d.provider,
    action_type: d.action_type,
    payload_template: payload,
    on_failure: d.on_failure || undefined,
    delay_seconds: d.delay_seconds ? Number(d.delay_seconds) : undefined,
    branches: d.branches,
    default_next: d.default_next || undefined,
  }
}

export function configToDraft(c: ChainStepConfig): StepDraft {
  if (c.sub_chain) {
    return { ...newStepDraft('sub_chain'), name: c.name, sub_chain: c.sub_chain }
  }
  if (c.parallel) {
    const p = c.parallel
    return {
      ...newStepDraft('parallel'),
      name: c.name,
      parallel_join: p.join ?? 'All',
      parallel_failure: p.on_failure ?? 'FailFast',
      parallel_timeout: p.timeout_seconds?.toString() ?? '',
      parallel_concurrency: p.max_concurrency?.toString() ?? '',
      parallel_sub_steps: (p.steps ?? []).map((s: ParallelSubStepConfig) => ({
        name: s.name,
        provider: s.provider,
        action_type: s.action_type,
        payload_template_json: JSON.stringify(s.payload_template ?? {}, null, 2),
        on_failure: s.on_failure ?? '',
      })),
    }
  }
  return {
    ...newStepDraft('provider'),
    name: c.name,
    provider: c.provider,
    action_type: c.action_type,
    payload_template_json: JSON.stringify(c.payload_template ?? {}, null, 2),
    on_failure: c.on_failure ?? '',
    delay_seconds: c.delay_seconds?.toString() ?? '',
    branches: c.branches ?? [],
    default_next: c.default_next ?? '',
  }
}

export function definitionToJson(def: ChainDefinition): string {
  return JSON.stringify(def, null, 2)
}

export const ON_FAILURE_OPTIONS = [
  { value: 'Abort', label: 'Abort' },
  { value: 'AbortNoDlq', label: 'Abort (no DLQ)' },
]

export const STEP_FAILURE_OPTIONS = [
  { value: '', label: '(default)' },
  { value: 'Abort', label: 'Abort' },
  { value: 'Skip', label: 'Skip' },
  { value: 'Dlq', label: 'DLQ' },
]

export const STEP_TYPE_OPTIONS = [
  { value: 'provider', label: 'Provider' },
  { value: 'sub_chain', label: 'Sub-Chain' },
  { value: 'parallel', label: 'Parallel' },
]

export const JOIN_OPTIONS = [
  { value: 'All', label: 'All (all must succeed)' },
  { value: 'Any', label: 'Any (first success wins)' },
]

export const PARALLEL_FAIL_OPTIONS = [
  { value: 'FailFast', label: 'FailFast (cancel on first failure)' },
  { value: 'BestEffort', label: 'BestEffort (run all)' },
]

export const BRANCH_OP_OPTIONS = [
  { value: 'Eq', label: 'Eq' },
  { value: 'Neq', label: 'Neq' },
  { value: 'Contains', label: 'Contains' },
  { value: 'Exists', label: 'Exists' },
]
