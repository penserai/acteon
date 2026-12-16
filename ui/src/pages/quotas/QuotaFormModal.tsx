import { useState } from 'react'
import { Gauge } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { Modal } from '../../components/ui/Modal'
import { parseLabels, labelsToText } from '../../lib/format'
import type { CreateQuotaRequest, QuotaPolicy } from '../../types'
import {
  WINDOW_OPTIONS,
  BEHAVIOR_OPTIONS,
  behaviorChoice,
  type WindowChoice,
  type BehaviorChoice,
} from './quotaHelpers'
import shared from '../../styles/shared.module.css'
import styles from '../Quotas.module.css'

export function QuotaFormModal({ open, onClose, onSubmit, loading, title, initial }: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateQuotaRequest) => void
  loading: boolean
  title: string
  initial?: QuotaPolicy
}) {
  const [formPrincipal, setFormPrincipal] = useState(initial?.principal ?? '')
  const [perPrincipal, setPerPrincipal] = useState(initial?.per_principal ?? false)
  const [maxActions, setMaxActions] = useState(initial?.max_actions?.toString() ?? '1000')
  const [window, setWindow] = useState<WindowChoice>(
    typeof initial?.window === 'object' ? 'custom' : initial?.window ?? 'daily',
  )
  const [customSeconds, setCustomSeconds] = useState(
    typeof initial?.window === 'object' ? String(initial.window.custom.seconds) : '3600',
  )
  const [behavior, setBehavior] = useState<BehaviorChoice>(behaviorChoice(initial?.overage_behavior ?? 'block'))
  const initialBehavior = initial?.overage_behavior
  const [behaviorTarget, setBehaviorTarget] = useState(
    typeof initialBehavior === 'object'
      ? 'degrade' in initialBehavior ? initialBehavior.degrade.fallback_provider : initialBehavior.notify.target
      : '',
  )
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  const [description, setDescription] = useState(initial?.description ?? '')
  const [labelsText, setLabelsText] = useState(
    initial?.labels ? labelsToText(initial.labels) : '',
  )

  const handleSubmit = () => {
    const labels = parseLabels(labelsText)
    onSubmit({
      principal: formPrincipal.trim() ? formPrincipal.trim() : undefined,
      per_principal: perPrincipal,
      max_actions: parseInt(maxActions, 10) || 0,
      window: window === 'custom' ? customSeconds : window,
      overage_behavior: behavior === 'degrade'
        ? { degrade: { fallback_provider: behaviorTarget.trim() } }
        : behavior === 'notify' ? { notify: { target: behaviorTarget.trim() } } : behavior,
      enabled,
      description,
      labels,
    })
  }

  const isEdit = !!initial
  const isValid = Number.isSafeInteger(Number(maxActions)) && Number(maxActions) > 0
    && (window !== 'custom' || (Number.isSafeInteger(Number(customSeconds)) && Number(customSeconds) > 0))
    && ((behavior !== 'degrade' && behavior !== 'notify') || !!behaviorTarget.trim())

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={title}
      size="lg"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>Cancel</Button>
          <Button
            loading={loading}
            onClick={handleSubmit}
            disabled={!isValid}
            icon={<Gauge className="h-3.5 w-3.5" />}
          >
            {isEdit ? 'Update' : 'Create'}
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>

        <div className={shared.formGrid}>
          <Input
            label="Principal (caller id, optional)"
            value={formPrincipal}
            onChange={(e) => setFormPrincipal(e.target.value)}
            placeholder="leave blank to apply to all callers"
            disabled={isEdit || perPrincipal}
          />
          <Select
            label="Per-Principal Counter"
            options={[
              { value: 'false', label: 'Shared (one counter for the scope)' },
              { value: 'true', label: 'Per caller (separate counter per user)' },
            ]}
            value={perPrincipal ? 'true' : 'false'}
            onChange={(e) => setPerPrincipal(e.target.value === 'true')}
            disabled={!!formPrincipal.trim()}
          />
        </div>

        <div className={shared.formGrid}>
          <Input
            label="Max Actions *"
            type="number"
            value={maxActions}
            onChange={(e) => setMaxActions(e.target.value)}
            placeholder="1000"
            min="1"
          />
          <Select
            label="Window *"
            options={WINDOW_OPTIONS}
            value={window}
            onChange={(e) => setWindow(e.target.value as WindowChoice)}
          />
        </div>

        {window === 'custom' && (
          <Input label="Window seconds *" type="number" min="1" value={customSeconds}
            onChange={(e) => setCustomSeconds(e.target.value)} />
        )}

        <div className={shared.formGrid}>
          <Select
            label="Overage Behavior *"
            options={BEHAVIOR_OPTIONS}
            value={behavior}
            onChange={(e) => setBehavior(e.target.value as BehaviorChoice)}
          />
          <Select
            label="Status"
            options={[
              { value: 'true', label: 'Enabled' },
              { value: 'false', label: 'Disabled' },
            ]}
            value={enabled ? 'true' : 'false'}
            onChange={(e) => setEnabled(e.target.value === 'true')}
          />
        </div>

        {(behavior === 'degrade' || behavior === 'notify') && (
          <Input label={behavior === 'degrade' ? 'Fallback provider *' : 'Notification target *'}
            value={behaviorTarget} onChange={(e) => setBehaviorTarget(e.target.value)} />
        )}

        <Input
          label="Description"
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="Daily action limit for production"
        />

        <div>
          <label className={shared.textareaLabel} htmlFor="quota-labels">Labels (key=value, one per line)</label>
          <textarea
            id="quota-labels"
            value={labelsText}
            onChange={(e) => setLabelsText(e.target.value)}
            className={styles.textarea}
            placeholder={"team=platform\ntier=enterprise"}
          />
        </div>
      </div>
    </Modal>
  )
}
