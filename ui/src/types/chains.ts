// ---- Chains ----
export interface ChainSummary {
  chain_id: string
  chain_name: string
  status: string
  current_step: number
  total_steps: number
  started_at: string
  updated_at: string
}

export interface ChainStepStatus {
  name: string
  provider: string
  status: string
  response_body?: Record<string, unknown>
  error?: string
  completed_at?: string
  sub_chain?: string
  child_chain_id?: string
  parallel_sub_steps?: ChainStepStatus[]
  attempt?: number
  max_retries?: number
}

export interface ChainDetailResponse {
  wait_state?: ExecutionWaitState
  chain_id: string
  namespace: string
  tenant: string
  chain_name: string
  status: string
  current_step: number
  total_steps: number
  steps: ChainStepStatus[]
  started_at: string
  updated_at: string
  expires_at?: string
  cancel_reason?: string
  cancelled_by?: string
  execution_path: string[]
  parent_chain_id?: string
  child_chain_ids?: string[]
}

export interface BranchCondition {
  field: string
  operator: 'Eq' | 'Neq' | 'Contains' | 'Exists'
  value?: unknown
  target: string
}

export interface ParallelSubStepConfig {
  name: string
  provider: string
  action_type: string
  payload_template: Record<string, unknown>
  on_failure?: string
  branches: BranchCondition[]
}

export interface ParallelStepGroup {
  steps: ParallelSubStepConfig[]
  join: string
  on_failure: string
  timeout_seconds?: number
  max_concurrency?: number
}

export interface ChainStepConfig {
  name: string
  provider: string
  action_type: string
  payload_template: Record<string, unknown>
  on_failure?: string
  delay_seconds?: number
  branches: BranchCondition[]
  default_next?: string
  sub_chain?: string
  parallel?: ParallelStepGroup
}

export interface StepAttemptResponse {
  attempt: number
  started_at: string
  completed_at: string
  success: boolean
  duration_ms: number
  error: string | null
}

export interface StepHistoryEntry {
  name: string
  step_index: number
  current_attempt: number
  max_retries: number | null
  attempts: StepAttemptResponse[]
}

export interface ChainHistoryResponse {
  chain_id: string
  chain_name: string
  status: string
  steps: StepHistoryEntry[]
}

// ---- Execution event history ----
export interface ExecutionHistoryEvent {
  event_id: number
  timestamp: string
  event_type: string
  // Event-specific fields (step_name, signal_name, fire_at, error, ...).
  [key: string]: unknown
}

export interface ExecutionHistoryResponse {
  execution_id: string
  events: ExecutionHistoryEvent[]
  next_cursor?: string
}

// ---- Chain Definitions ----
export interface ChainDefinitionSummary {
  name: string
  steps_count: number
  has_branches: boolean
  has_parallel: boolean
  has_sub_chains: boolean
  on_failure: string
  timeout_seconds?: number
}

export interface ChainDefinitionListResponse {
  definitions: ChainDefinitionSummary[]
}

export interface ChainDefinition {
  name: string
  steps: ChainStepConfig[]
  on_failure: string
  timeout_seconds?: number
  on_cancel?: { provider: string; action_type: string }
}

// ---- Chain DAG ----
export interface DagNode {
  name: string
  node_type: 'step' | 'sub_chain' | 'parallel' | 'timer' | 'wait_for_signal' | 'worker'
  provider?: string
  action_type?: string
  sub_chain_name?: string
  status?: string
  child_chain_id?: string
  children?: DagResponse
  parallel_children?: DagNode[]
  parallel_join?: string
  attempt?: number
  max_retries?: number
}

export interface DagEdge {
  source: string
  target: string
  label?: string
  on_execution_path: boolean
}

export interface DagResponse {
  chain_name: string
  chain_id?: string
  status?: string
  nodes: DagNode[]
  edges: DagEdge[]
  execution_path: string[]
}


// ---- Executions visibility ----

export interface ExecutionWaitState {
  kind: 'timer' | 'signal' | 'worker' | 'provider'
  // Kind-specific fields (step_index, fire_at, signal_name, task_id, queue,
  // timeout_at, ...).
  [key: string]: unknown
}

export interface ExecutionSummary {
  execution_id: string
  chain_name: string
  version: number
  status: string
  current_step: number
  total_steps: number
  started_at: string
  updated_at: string
  search_attributes: Record<string, unknown>
  wait_state?: ExecutionWaitState
  parent_execution_id?: string
}

export interface ListExecutionsResponse {
  executions: ExecutionSummary[]
  next_cursor?: string
}

// ---- Workflows ----

export interface WorkflowCheckpoint {
  seq: number
  name: string
  data: unknown
  recorded_at: string
}

export interface WorkflowExecutionSummary {
  execution_id: string
  workflow: string
  queue: string
  status: string
  input: unknown
  result?: unknown
  error?: string
  checkpoints: WorkflowCheckpoint[]
  awaiting?: Record<string, unknown>
  parent_id?: string
  children?: string[]
  search_attributes: Record<string, unknown>
  created_at: string
  updated_at: string
}

export interface ListWorkflowExecutionsResponse {
  executions: WorkflowExecutionSummary[]
  next_cursor?: string
}

export interface PrincipalIdentity {
  id: string
  kind: 'human' | 'agent' | 'service' | 'system'
}
export interface CredentialIdentity {
  scope: { namespace: string; tenant: string }
  credential_id: string
  authority_id?: string | null
  auth_method: string
  role: string
  principal: PrincipalIdentity | null
}

export interface PermitReference {
  id: string
  accepted_revision: number
}

export type * from "./governance"

export type * from "./workforce"
