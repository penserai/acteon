import { useState } from 'react'
import { RefreshCw } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { Modal } from '../../components/ui/Modal'
import type { CreateRecurringActionRequest } from '../../types'
import { CRON_PRESETS, TIMEZONE_OPTIONS, describeCron } from './recurringHelpers'
import shared from '../../styles/shared.module.css'
import styles from '../RecurringActions.module.css'

export function CreateRecurringModal({ open, onClose, onSubmit, loading }: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateRecurringActionRequest) => void
  loading: boolean
}) {
  const [cronExpr, setCronExpr] = useState('')
  const [timezone, setTimezone] = useState('UTC')
  const [provider, setProvider] = useState('')
  const [actionType, setActionType] = useState('')
  const [payload, setPayload] = useState('{\n  \n}')
  const [payloadError, setPayloadError] = useState('')
  const [description, setDescription] = useState('')
  const [endsAt, setEndsAt] = useState('')
  const [maxExec, setMaxExec] = useState('')

  const cronDesc = cronExpr ? describeCron(cronExpr) : ''
  const isCronValid = cronExpr.trim().split(/\s+/).length >= 5

  const handlePreset = (value: string) => {
    if (value) setCronExpr(value)
  }

  const handleSubmit = () => {
    let parsed: Record<string, unknown>
    try {
      parsed = JSON.parse(payload)
      setPayloadError('')
    } catch {
      setPayloadError('Invalid JSON')
      return
    }

    onSubmit({
      cron_expression: cronExpr,
      timezone,
      provider,
      action_type: actionType,
      payload: parsed,
      description: description || undefined,
      ends_at: endsAt || undefined,
      max_executions: maxExec ? parseInt(maxExec, 10) : undefined,
    })
  }

  const isValid = cronExpr && isCronValid && provider && actionType

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="Create Recurring Action"
      size="lg"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>Cancel</Button>
          <Button
            loading={loading}
            onClick={handleSubmit}
            disabled={!isValid}
            icon={<RefreshCw className="h-3.5 w-3.5" />}
          >
            Create
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>
        <div className={shared.formGrid}>
        </div>

        <div className={styles.cronPresetRow}>
          <Input
            label="Cron Expression *"
            value={cronExpr}
            onChange={(e) => setCronExpr(e.target.value)}
            placeholder="0 9 * * MON-FRI"
          />
          <div className={styles.cronPresetSelect}>
            <Select
              label="Presets"
              options={CRON_PRESETS}
              value=""
              onChange={(e) => handlePreset(e.target.value)}
            />
          </div>
        </div>
        {cronExpr && (
          <p className={isCronValid ? styles.cronHint : styles.cronHintError}>
            {isCronValid ? cronDesc || cronExpr : 'Invalid cron expression (need 5 fields: minute hour day month weekday)'}
          </p>
        )}

        <Select
          label="Timezone"
          options={TIMEZONE_OPTIONS}
          value={timezone}
          onChange={(e) => setTimezone(e.target.value)}
        />

        <div className={shared.formGrid}>
          <Input label="Provider *" value={provider} onChange={(e) => setProvider(e.target.value)} placeholder="email" />
          <Input label="Action Type *" value={actionType} onChange={(e) => setActionType(e.target.value)} placeholder="send-notification" />
        </div>

        <div>
          <label className={shared.textareaLabel} htmlFor="recurring-payload">Payload (JSON) *</label>
          <textarea
            id="recurring-payload"
            value={payload}
            onChange={(e) => setPayload(e.target.value)}
            className={styles.textarea}
          />
          {payloadError && <p className={styles.errorText}>{payloadError}</p>}
        </div>

        <Input
          label="Description"
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="Weekday morning digest"
        />

        <div className={styles.optionalSection}>
          <span className={styles.optionalLabel}>Optional Settings</span>
          <div className={shared.formGrid}>
            <Input
              label="End Date"
              type="datetime-local"
              value={endsAt}
              onChange={(e) => setEndsAt(e.target.value)}
            />
            <Input
              label="Max Executions"
              type="number"
              value={maxExec}
              onChange={(e) => setMaxExec(e.target.value)}
              placeholder="Unlimited"
              min="1"
            />
          </div>
        </div>
      </div>
    </Modal>
  )
}
