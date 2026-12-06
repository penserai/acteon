import { useState } from 'react'
import { Plus, Trash2, ChevronDown, ArrowUp, ArrowDown } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import type { BranchCondition } from '../../types'
import {
  BRANCH_OP_OPTIONS,
  JOIN_OPTIONS,
  PARALLEL_FAIL_OPTIONS,
  STEP_FAILURE_OPTIONS,
  type ParallelSubStep,
  type StepDraft,
} from './drafts'
import shared from '../../styles/shared.module.css'
import styles from '../ChainDefinitions.module.css'

interface StepCardProps {
  step: StepDraft
  idx: number
  total: number
  expanded: boolean
  onToggle: () => void
  onUpdate: (patch: Partial<StepDraft>) => void
  onRemove: () => void
  onMoveUp: () => void
  onMoveDown: () => void
  onAddBranch: () => void
  onUpdateBranch: (bi: number, patch: Partial<BranchCondition>) => void
  onRemoveBranch: (bi: number) => void
  onAddSubStep: () => void
  onUpdateSubStep: (si: number, patch: Partial<ParallelSubStep>) => void
  onRemoveSubStep: (si: number) => void
}

export function StepCard({
  step, idx, total, expanded, onToggle, onUpdate, onRemove,
  onMoveUp, onMoveDown, onAddBranch, onUpdateBranch, onRemoveBranch,
  onAddSubStep, onUpdateSubStep, onRemoveSubStep,
}: StepCardProps) {
  const [showBranches, setShowBranches] = useState(step.branches.length > 0)

  const typeBadge = step.type === 'sub_chain'
    ? <span className={styles.badgeSubChain}>Sub-Chain</span>
    : step.type === 'parallel'
      ? <span className={styles.badgeParallel}>Parallel</span>
      : <span className={styles.badgeProvider}>Provider</span>

  return (
    <div className={styles.stepCard}>
      <div className={styles.stepCardHeader}>
        {typeBadge}
        <button
          type="button"
          className={styles.stepName}
          onClick={onToggle}
          aria-expanded={expanded}
          aria-label={`${expanded ? 'Collapse' : 'Expand'} step ${step.name || idx + 1}`}
        >
          {step.name || `(step ${idx + 1})`}
        </button>
        <div className={styles.stepReorderGroup}>
          <button
            type="button"
            className={styles.reorderBtn}
            onClick={onMoveUp}
            disabled={idx === 0}
            aria-label="Move step up"
          >
            <ArrowUp className="h-3.5 w-3.5" aria-hidden />
          </button>
          <button
            type="button"
            className={styles.reorderBtn}
            onClick={onMoveDown}
            disabled={idx === total - 1}
            aria-label="Move step down"
          >
            <ArrowDown className="h-3.5 w-3.5" aria-hidden />
          </button>
          <Button
            variant="ghost"
            size="sm"
            icon={<Trash2 className="h-3.5 w-3.5" />}
            onClick={onRemove}
            aria-label="Remove step"
          />
        </div>
        <ChevronDown
          className={`${styles.stepChevron} ${expanded ? styles.stepChevronOpen : ''}`}
          aria-hidden
          onClick={onToggle}
        />
      </div>

      {expanded && (
        <div className={styles.stepCardBody}>
          <Input
            label="Step Name *"
            value={step.name}
            onChange={(e) => onUpdate({ name: e.target.value })}
            placeholder="send-notification"
          />

          {step.type === 'provider' && (
            <ProviderStepFields
              step={step}
              onUpdate={onUpdate}
              showBranches={showBranches}
              onToggleBranches={() => setShowBranches((v) => !v)}
              onAddBranch={onAddBranch}
              onUpdateBranch={onUpdateBranch}
              onRemoveBranch={onRemoveBranch}
            />
          )}

          {step.type === 'sub_chain' && (
            <Input
              label="Sub-Chain Name *"
              value={step.sub_chain}
              onChange={(e) => onUpdate({ sub_chain: e.target.value })}
              placeholder="notification-chain"
            />
          )}

          {step.type === 'parallel' && (
            <ParallelStepFields
              step={step}
              onUpdate={onUpdate}
              onAddSubStep={onAddSubStep}
              onUpdateSubStep={onUpdateSubStep}
              onRemoveSubStep={onRemoveSubStep}
            />
          )}
        </div>
      )}
    </div>
  )
}

// ---- Provider Step Fields ----

function ProviderStepFields({ step, onUpdate, showBranches, onToggleBranches, onAddBranch, onUpdateBranch, onRemoveBranch }: {
  step: StepDraft
  onUpdate: (patch: Partial<StepDraft>) => void
  showBranches: boolean
  onToggleBranches: () => void
  onAddBranch: () => void
  onUpdateBranch: (bi: number, patch: Partial<BranchCondition>) => void
  onRemoveBranch: (bi: number) => void
}) {
  return (
    <>
      <div className={shared.formGrid}>
        <Input
          label="Provider *"
          value={step.provider}
          onChange={(e) => onUpdate({ provider: e.target.value })}
          placeholder="slack"
        />
        <Input
          label="Action Type *"
          value={step.action_type}
          onChange={(e) => onUpdate({ action_type: e.target.value })}
          placeholder="send-message"
        />
      </div>

      <div>
        <label className={shared.textareaLabel} htmlFor={`payload-${step.name}`}>Payload Template (JSON)</label>
        <textarea
          id={`payload-${step.name}`}
          className={shared.textarea}
          value={step.payload_template_json}
          onChange={(e) => onUpdate({ payload_template_json: e.target.value })}
          rows={3}
          spellCheck={false}
        />
      </div>

      <div className={shared.formGrid}>
        <Select
          label="On Failure"
          options={STEP_FAILURE_OPTIONS}
          value={step.on_failure}
          onChange={(e) => onUpdate({ on_failure: e.target.value })}
        />
        <Input
          label="Delay (seconds)"
          type="number"
          value={step.delay_seconds}
          onChange={(e) => onUpdate({ delay_seconds: e.target.value })}
          placeholder="(none)"
          min="0"
        />
      </div>

      <Input
        label="Default Next Step"
        value={step.default_next}
        onChange={(e) => onUpdate({ default_next: e.target.value })}
        placeholder="(none)"
      />

      {/* Branches */}
      <div>
        <div className={styles.branchSectionHeader}>
          <button
            type="button"
            className={styles.collapsibleToggle}
            onClick={onToggleBranches}
            aria-expanded={showBranches}
          >
            <ChevronDown
              className={`${styles.stepChevron} ${showBranches ? styles.stepChevronOpen : ''}`}
              aria-hidden
            />
            Branches ({step.branches.length})
          </button>
          {showBranches && (
            <Button
              size="sm"
              variant="secondary"
              icon={<Plus className="h-3.5 w-3.5" />}
              onClick={onAddBranch}
            >
              Add Branch
            </Button>
          )}
        </div>
        {showBranches && step.branches.length > 0 && (
          <div className={styles.branchList}>
            {step.branches.map((branch, bi) => (
              <div key={bi} className={styles.branchRow}>
                <Input
                  placeholder="field"
                  value={branch.field}
                  onChange={(e) => onUpdateBranch(bi, { field: e.target.value })}
                  aria-label={`Branch ${bi + 1} field`}
                />
                <Select
                  options={BRANCH_OP_OPTIONS}
                  value={branch.operator}
                  onChange={(e) => onUpdateBranch(bi, { operator: e.target.value as BranchCondition['operator'] })}
                  aria-label={`Branch ${bi + 1} operator`}
                />
                <Input
                  placeholder="value"
                  value={String(branch.value ?? '')}
                  onChange={(e) => onUpdateBranch(bi, { value: e.target.value })}
                  aria-label={`Branch ${bi + 1} value`}
                />
                <Input
                  placeholder="target step"
                  value={branch.target}
                  onChange={(e) => onUpdateBranch(bi, { target: e.target.value })}
                  aria-label={`Branch ${bi + 1} target`}
                />
                <Button
                  variant="ghost"
                  size="sm"
                  icon={<Trash2 className="h-3.5 w-3.5" />}
                  onClick={() => onRemoveBranch(bi)}
                  aria-label={`Remove branch ${bi + 1}`}
                />
              </div>
            ))}
          </div>
        )}
      </div>
    </>
  )
}

// ---- Parallel Step Fields ----

function ParallelStepFields({ step, onUpdate, onAddSubStep, onUpdateSubStep, onRemoveSubStep }: {
  step: StepDraft
  onUpdate: (patch: Partial<StepDraft>) => void
  onAddSubStep: () => void
  onUpdateSubStep: (si: number, patch: Partial<ParallelSubStep>) => void
  onRemoveSubStep: (si: number) => void
}) {
  return (
    <>
      <div className={shared.formGrid}>
        <Select
          label="Join Policy"
          options={JOIN_OPTIONS}
          value={step.parallel_join}
          onChange={(e) => onUpdate({ parallel_join: e.target.value })}
        />
        <Select
          label="Failure Policy"
          options={PARALLEL_FAIL_OPTIONS}
          value={step.parallel_failure}
          onChange={(e) => onUpdate({ parallel_failure: e.target.value })}
        />
      </div>
      <div className={shared.formGrid}>
        <Input
          label="Timeout (seconds)"
          type="number"
          value={step.parallel_timeout}
          onChange={(e) => onUpdate({ parallel_timeout: e.target.value })}
          placeholder="(none)"
          min="1"
        />
        <Input
          label="Max Concurrency"
          type="number"
          value={step.parallel_concurrency}
          onChange={(e) => onUpdate({ parallel_concurrency: e.target.value })}
          placeholder="(unlimited)"
          min="1"
        />
      </div>

      <div>
        <div className={styles.branchSectionHeader}>
          <span className={shared.sectionTitle}>Sub-steps ({step.parallel_sub_steps.length})</span>
          <Button
            size="sm"
            variant="secondary"
            icon={<Plus className="h-3.5 w-3.5" />}
            onClick={onAddSubStep}
          >
            Add Sub-step
          </Button>
        </div>
        <div className={styles.subStepList}>
          {step.parallel_sub_steps.map((sub, si) => (
            <ParallelSubStepCard
              key={si}
              sub={sub}
              si={si}
              onUpdate={(patch) => onUpdateSubStep(si, patch)}
              onRemove={() => onRemoveSubStep(si)}
            />
          ))}
        </div>
      </div>
    </>
  )
}

// ---- Parallel Sub-step Card ----

function ParallelSubStepCard({ sub, si, onUpdate, onRemove }: {
  sub: ParallelSubStep
  si: number
  onUpdate: (patch: Partial<ParallelSubStep>) => void
  onRemove: () => void
}) {
  const [open, setOpen] = useState(true)
  return (
    <div className={styles.stepCard}>
      <div className={styles.stepCardHeader}>
        <span className={styles.badgeProvider}>Provider</span>
        <button
          type="button"
          className={styles.stepName}
          onClick={() => setOpen((v) => !v)}
          aria-expanded={open}
          aria-label={`${open ? 'Collapse' : 'Expand'} sub-step ${sub.name || si + 1}`}
        >
          {sub.name || `(sub-step ${si + 1})`}
        </button>
        <Button
          variant="ghost"
          size="sm"
          icon={<Trash2 className="h-3.5 w-3.5" />}
          onClick={onRemove}
          aria-label="Remove sub-step"
        />
        <ChevronDown
          className={`${styles.stepChevron} ${open ? styles.stepChevronOpen : ''}`}
          aria-hidden
          onClick={() => setOpen((v) => !v)}
        />
      </div>
      {open && (
        <div className={styles.stepCardBody}>
          <Input
            label="Sub-step Name *"
            value={sub.name}
            onChange={(e) => onUpdate({ name: e.target.value })}
            placeholder="step-a"
          />
          <div className={shared.formGrid}>
            <Input
              label="Provider *"
              value={sub.provider}
              onChange={(e) => onUpdate({ provider: e.target.value })}
              placeholder="email"
            />
            <Input
              label="Action Type *"
              value={sub.action_type}
              onChange={(e) => onUpdate({ action_type: e.target.value })}
              placeholder="send"
            />
          </div>
          <div>
            <label className={shared.textareaLabel} htmlFor={`sub-payload-${si}`}>Payload Template (JSON)</label>
            <textarea
              id={`sub-payload-${si}`}
              className={shared.textarea}
              value={sub.payload_template_json}
              onChange={(e) => onUpdate({ payload_template_json: e.target.value })}
              rows={2}
              spellCheck={false}
            />
          </div>
          <Select
            label="On Failure"
            options={STEP_FAILURE_OPTIONS}
            value={sub.on_failure}
            onChange={(e) => onUpdate({ on_failure: e.target.value })}
          />
        </div>
      )}
    </div>
  )
}
