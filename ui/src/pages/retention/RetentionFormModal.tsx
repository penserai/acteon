import { useState } from 'react'
import { Clock } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { Modal } from '../../components/ui/Modal'
import { parseLabels, labelsToText } from '../../lib/format'
import type { CreateRetentionRequest, RetentionPolicy } from '../../types'
import shared from '../../styles/shared.module.css'
import styles from '../RetentionPolicies.module.css'

export function RetentionFormModal({ open, onClose, onSubmit, loading, title, initial }: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateRetentionRequest) => void
  loading: boolean
  title: string
  initial?: RetentionPolicy
}) {
  const [auditTtl, setAuditTtl] = useState(initial?.audit_ttl_seconds?.toString() ?? '')
  const [stateTtl, setStateTtl] = useState(initial?.state_ttl_seconds?.toString() ?? '')
  const [timelineTtl, setTimelineTtl] = useState(initial?.timeline_ttl_seconds?.toString() ?? '')
  const [cdcLedgerTtl, setCdcLedgerTtl] = useState(initial?.cdc_ledger_ttl_seconds?.toString() ?? '')
  const [cdcArchiveTtl, setCdcArchiveTtl] = useState(initial?.cdc_archive_ttl_seconds?.toString() ?? '')
  const [eventTtl, setEventTtl] = useState(initial?.event_ttl_seconds?.toString() ?? '')
  const [complianceHold, setComplianceHold] = useState(initial?.compliance_hold ?? false)
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  const [description, setDescription] = useState(initial?.description ?? '')
  const [labelsText, setLabelsText] = useState(
    initial?.labels ? labelsToText(initial.labels) : '',
  )

  // Reset form when initial changes (opening edit modal for different item)
  const initialId = initial?.id

  const handleSubmit = () => {
    const labels = parseLabels(labelsText)
    onSubmit({
      audit_ttl_seconds: auditTtl ? parseInt(auditTtl, 10) : null,
      state_ttl_seconds: stateTtl ? parseInt(stateTtl, 10) : null,
      timeline_ttl_seconds: timelineTtl ? parseInt(timelineTtl, 10) : null,
      cdc_ledger_ttl_seconds: cdcLedgerTtl ? parseInt(cdcLedgerTtl, 10) : null,
      cdc_archive_ttl_seconds: cdcArchiveTtl ? parseInt(cdcArchiveTtl, 10) : null,
      event_ttl_seconds: eventTtl ? parseInt(eventTtl, 10) : null,
      compliance_hold: complianceHold,
      enabled,
      description: description || null,
      labels: Object.keys(labels).length > 0 ? labels : undefined,
    })
  }

  const isEdit = !!initial
  const isValid = true

  return (
    <Modal
      key={initialId ?? 'create'}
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
            icon={<Clock className="h-3.5 w-3.5" />}
          >
            {isEdit ? 'Update' : 'Create'}
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>

        <div className={shared.formGrid}>
          <Input
            label="Audit TTL (seconds)"
            type="number"
            value={auditTtl}
            onChange={(e) => setAuditTtl(e.target.value)}
            placeholder="2592000 (30 days)"
            min="0"
          />
          <Input
            label="State TTL (seconds)"
            type="number"
            value={stateTtl}
            onChange={(e) => setStateTtl(e.target.value)}
            placeholder="604800 (7 days)"
            min="0"
          />
        </div>

        <div className={shared.formGrid}>
          <Input
            label="Event TTL (seconds)"
            type="number"
            value={eventTtl}
            onChange={(e) => setEventTtl(e.target.value)}
            placeholder="86400 (1 day)"
            min="0"
          />
          <Input label="Timeline events TTL (seconds)" type="number" min="1" value={timelineTtl} onChange={(e) => setTimelineTtl(e.target.value)} placeholder="604800" />
          <Input label="Local CDC ledger TTL (seconds)" type="number" min="1" value={cdcLedgerTtl} onChange={(e) => setCdcLedgerTtl(e.target.value)} placeholder="86400" />
          <Input label="CDC archive TTL (seconds)" type="number" min="1" value={cdcArchiveTtl} onChange={(e) => setCdcArchiveTtl(e.target.value)} placeholder="2592000" />
          <Select
            label="Compliance Hold"
            options={[
              { value: 'false', label: 'Disabled' },
              { value: 'true', label: 'Enabled' },
            ]}
            value={complianceHold ? 'true' : 'false'}
            onChange={(e) => setComplianceHold(e.target.value === 'true')}
          />
        </div>

        <Select
          label="Status"
          options={[
            { value: 'true', label: 'Enabled' },
            { value: 'false', label: 'Disabled' },
          ]}
          value={enabled ? 'true' : 'false'}
          onChange={(e) => setEnabled(e.target.value === 'true')}
        />

        <Input
          label="Description"
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="30-day retention for production audit logs"
        />

        <div>
          <label className={shared.textareaLabel} htmlFor="retention-labels">Labels (key=value, one per line)</label>
          <textarea
            id="retention-labels"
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
