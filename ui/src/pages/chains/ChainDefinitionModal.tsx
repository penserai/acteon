import { useState } from 'react'
import { Plus, ChevronDown, GitBranch } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { Modal } from '../../components/ui/Modal'
import { Tabs } from '../../components/ui/Tabs'
import type { BranchCondition, ChainDefinition } from '../../types'
import {
  ON_FAILURE_OPTIONS,
  STEP_TYPE_OPTIONS,
  configToDraft,
  definitionToJson,
  draftToConfig,
  newStepDraft,
  newSubStep,
  type ParallelSubStep,
  type StepDraft,
  type StepType,
} from './drafts'
import { StepCard } from './StepEditor'
import shared from '../../styles/shared.module.css'
import styles from '../ChainDefinitions.module.css'

export function ChainDefinitionModal({ open, onClose, onSave, loading, initial }: {
  open: boolean
  onClose: () => void
  onSave: (def: ChainDefinition) => void
  loading: boolean
  initial: ChainDefinition | null
}) {
  const isEdit = !!initial

  // Metadata
  const [name, setName] = useState(initial?.name ?? '')
  const [onFailure, setOnFailure] = useState(initial?.on_failure ?? 'Abort')
  const [timeout, setTimeout] = useState(initial?.timeout_seconds?.toString() ?? '')
  const [showCancelNotif, setShowCancelNotif] = useState(!!initial?.on_cancel)
  const [cancelProvider, setCancelProvider] = useState(initial?.on_cancel?.provider ?? '')
  const [cancelAction, setCancelAction] = useState(initial?.on_cancel?.action_type ?? '')

  // Steps
  const [steps, setSteps] = useState<StepDraft[]>(() =>
    (initial?.steps ?? []).map(configToDraft),
  )
  const [expandedSteps, setExpandedSteps] = useState<Set<number>>(new Set())
  const [newStepType, setNewStepType] = useState<StepType>('provider')

  // Tab: 'visual' | 'json'
  const [activeTab, setActiveTab] = useState('visual')
  const [jsonText, setJsonText] = useState(() =>
    definitionToJson(initial ?? { name: '', steps: [], on_failure: 'Abort' }),
  )
  const [jsonError, setJsonError] = useState<string | null>(null)

  // Sync visual -> JSON whenever visual state changes
  function buildDefinition(): ChainDefinition {
    return {
      name,
      on_failure: onFailure,
      timeout_seconds: timeout ? Number(timeout) : undefined,
      on_cancel: showCancelNotif && cancelProvider
        ? { provider: cancelProvider, action_type: cancelAction }
        : undefined,
      steps: steps.map(draftToConfig),
    }
  }

  function syncVisualToJson() {
    setJsonText(definitionToJson(buildDefinition()))
    setJsonError(null)
  }

  function syncJsonToVisual(text: string) {
    setJsonText(text)
    try {
      const parsed = JSON.parse(text) as ChainDefinition
      setName(parsed.name ?? '')
      setOnFailure(parsed.on_failure ?? 'Abort')
      setTimeout(parsed.timeout_seconds?.toString() ?? '')
      const hasCancel = !!(parsed.on_cancel?.provider)
      setShowCancelNotif(hasCancel)
      setCancelProvider(parsed.on_cancel?.provider ?? '')
      setCancelAction(parsed.on_cancel?.action_type ?? '')
      setSteps((parsed.steps ?? []).map(configToDraft))
      setJsonError(null)
    } catch (e) {
      setJsonError((e as Error).message)
    }
  }

  function handleTabChange(tab: string) {
    if (tab === 'json' && activeTab === 'visual') {
      syncVisualToJson()
    }
    setActiveTab(tab)
  }

  // Step helpers
  function toggleStep(idx: number) {
    setExpandedSteps((prev) => {
      const next = new Set(prev)
      if (next.has(idx)) next.delete(idx)
      else next.add(idx)
      return next
    })
  }

  function updateStep(idx: number, patch: Partial<StepDraft>) {
    setSteps((prev) => prev.map((s, i) => i === idx ? { ...s, ...patch } : s))
  }

  function removeStep(idx: number) {
    setSteps((prev) => prev.filter((_, i) => i !== idx))
    setExpandedSteps((prev) => {
      const next = new Set<number>()
      prev.forEach((v) => { if (v < idx) next.add(v); else if (v > idx) next.add(v - 1) })
      return next
    })
  }

  function moveStep(idx: number, dir: -1 | 1) {
    const target = idx + dir
    if (target < 0 || target >= steps.length) return
    setSteps((prev) => {
      const next = [...prev]
      ;[next[idx], next[target]] = [next[target], next[idx]]
      return next
    })
    setExpandedSteps((prev) => {
      const next = new Set<number>()
      prev.forEach((v) => {
        if (v === idx) next.add(target)
        else if (v === target) next.add(idx)
        else next.add(v)
      })
      return next
    })
  }

  function addStep() {
    const draft = newStepDraft(newStepType)
    setSteps((prev) => [...prev, draft])
    setExpandedSteps((prev) => new Set([...prev, steps.length]))
  }

  // Branch helpers for a step
  function addBranch(stepIdx: number) {
    updateStep(stepIdx, {
      branches: [...steps[stepIdx].branches, { field: '', operator: 'Eq', value: '', target: '' }],
    })
  }

  function updateBranch(stepIdx: number, branchIdx: number, patch: Partial<BranchCondition>) {
    const next = steps[stepIdx].branches.map((b, i) => i === branchIdx ? { ...b, ...patch } : b)
    updateStep(stepIdx, { branches: next })
  }

  function removeBranch(stepIdx: number, branchIdx: number) {
    updateStep(stepIdx, { branches: steps[stepIdx].branches.filter((_, i) => i !== branchIdx) })
  }

  // Parallel sub-step helpers
  function addSubStep(stepIdx: number) {
    updateStep(stepIdx, { parallel_sub_steps: [...steps[stepIdx].parallel_sub_steps, newSubStep()] })
  }

  function updateSubStep(stepIdx: number, subIdx: number, patch: Partial<ParallelSubStep>) {
    const next = steps[stepIdx].parallel_sub_steps.map((s, i) => i === subIdx ? { ...s, ...patch } : s)
    updateStep(stepIdx, { parallel_sub_steps: next })
  }

  function removeSubStep(stepIdx: number, subIdx: number) {
    updateStep(stepIdx, {
      parallel_sub_steps: steps[stepIdx].parallel_sub_steps.filter((_, i) => i !== subIdx),
    })
  }

  function handleSave() {
    if (activeTab === 'json') {
      try {
        const parsed = JSON.parse(jsonText) as ChainDefinition
        onSave(parsed)
      } catch (e) {
        setJsonError((e as Error).message)
      }
    } else {
      onSave(buildDefinition())
    }
  }

  const isValid = name.trim().length > 0

  return (
    <Modal
      key={initial?.name ?? 'create'}
      open={open}
      onClose={onClose}
      title={isEdit ? `Edit — ${initial?.name}` : 'Create Chain Definition'}
      size="xl"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>Cancel</Button>
          <Button
            loading={loading}
            onClick={handleSave}
            disabled={!isValid}
            icon={<GitBranch className="h-3.5 w-3.5" />}
          >
            {isEdit ? 'Update' : 'Create'}
          </Button>
        </>
      }
    >
      <div className={styles.modalTabBar}>
        <Tabs
          tabs={[
            { id: 'visual', label: 'Visual' },
            { id: 'json', label: 'JSON' },
          ]}
          active={activeTab}
          onChange={handleTabChange}
          size="sm"
        />
      </div>

      {activeTab === 'visual' && (
        <div className={shared.formSection}>
          {/* Metadata */}
          <div className={shared.formGrid}>
            <Input
              label="Name *"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="my-chain"
              disabled={isEdit}
            />
            <Select
              label="Failure Policy *"
              options={ON_FAILURE_OPTIONS}
              value={onFailure}
              onChange={(e) => setOnFailure(e.target.value)}
            />
          </div>

          <div className={shared.formGrid}>
            <Input
              label="Timeout (seconds)"
              type="number"
              value={timeout}
              onChange={(e) => setTimeout(e.target.value)}
              placeholder="(none)"
              min="1"
            />
            <div />
          </div>

          {/* Cancel notification */}
          <div>
            <button
              type="button"
              className={styles.collapsibleToggle}
              onClick={() => setShowCancelNotif((v) => !v)}
              aria-expanded={showCancelNotif}
            >
              <ChevronDown
                className={`${styles.stepChevron} ${showCancelNotif ? styles.stepChevronOpen : ''}`}
                aria-hidden
              />
              Cancel Notification
            </button>
            {showCancelNotif && (
              <div className={styles.cancelNotifSection}>
                <div className={shared.formGrid}>
                  <Input
                    label="Provider"
                    value={cancelProvider}
                    onChange={(e) => setCancelProvider(e.target.value)}
                    placeholder="slack"
                  />
                  <Input
                    label="Action Type"
                    value={cancelAction}
                    onChange={(e) => setCancelAction(e.target.value)}
                    placeholder="send-message"
                  />
                </div>
              </div>
            )}
          </div>

          {/* Steps */}
          <div>
            <h3 className={shared.sectionTitle}>Steps ({steps.length})</h3>
            <div className={styles.stepList}>
              {steps.map((step, idx) => (
                <StepCard
                  key={idx}
                  step={step}
                  idx={idx}
                  total={steps.length}
                  expanded={expandedSteps.has(idx)}
                  onToggle={() => toggleStep(idx)}
                  onUpdate={(patch) => updateStep(idx, patch)}
                  onRemove={() => removeStep(idx)}
                  onMoveUp={() => moveStep(idx, -1)}
                  onMoveDown={() => moveStep(idx, 1)}
                  onAddBranch={() => addBranch(idx)}
                  onUpdateBranch={(bi, patch) => updateBranch(idx, bi, patch)}
                  onRemoveBranch={(bi) => removeBranch(idx, bi)}
                  onAddSubStep={() => addSubStep(idx)}
                  onUpdateSubStep={(si, patch) => updateSubStep(idx, si, patch)}
                  onRemoveSubStep={(si) => removeSubStep(idx, si)}
                />
              ))}
            </div>

            <div className={styles.addStepBar}>
              <Select
                options={STEP_TYPE_OPTIONS}
                value={newStepType}
                onChange={(e) => setNewStepType(e.target.value as StepType)}
              />
              <Button
                size="sm"
                variant="secondary"
                icon={<Plus className="h-3.5 w-3.5" />}
                onClick={addStep}
              >
                Add Step
              </Button>
            </div>
          </div>
        </div>
      )}

      {activeTab === 'json' && (
        <div>
          <label className={shared.textareaLabel} htmlFor="chain-def-json">
            Chain Definition JSON
          </label>
          <textarea
            id="chain-def-json"
            className={styles.jsonTextarea}
            value={jsonText}
            onChange={(e) => syncJsonToVisual(e.target.value)}
            spellCheck={false}
            aria-describedby={jsonError ? 'json-error' : undefined}
          />
          {jsonError && (
            <p id="json-error" role="alert" className={styles.jsonError}>
              {jsonError}
            </p>
          )}
        </div>
      )}
    </Modal>
  )
}

