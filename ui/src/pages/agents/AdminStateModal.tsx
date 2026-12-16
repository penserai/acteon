import { useEffect, useState } from 'react'
import type { SetBusAgentAdminState } from '../../api/hooks/useBus'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Modal } from '../../components/ui/Modal'
import shared from '../../styles/shared.module.css'
import styles from '../Agents.module.css'

export function AdminStateModal({
  open,
  mode,
  onClose,
  onSubmit,
  loading,
}: {
  open: boolean
  mode: 'suspend' | 'ban' | null
  onClose: () => void
  onSubmit: (body: SetBusAgentAdminState) => void
  loading: boolean
}) {
  const [reason, setReason] = useState('')
  const [expiresAt, setExpiresAt] = useState('')

  useEffect(() => {
    if (!open) return
    const t = setTimeout(() => {
      setReason('')
      setExpiresAt('')
    }, 0)
    return () => clearTimeout(t)
  }, [open])

  if (!mode) return null

  const isSuspend = mode === 'suspend'

  function submit() {
    const body: SetBusAgentAdminState = {
      admin_state: isSuspend ? 'suspended' : 'banned',
      reason: reason.trim() || undefined,
    }
    if (isSuspend && expiresAt) {
      // datetime-local gives `YYYY-MM-DDTHH:MM` — append :00Z for RFC-3339.
      body.expires_at = `${expiresAt}:00Z`
    }
    onSubmit(body)
  }

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={isSuspend ? 'Suspend agent' : 'Ban agent'}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button
            variant={isSuspend ? 'secondary' : 'danger'}
            onClick={submit}
            loading={loading}
          >
            {isSuspend ? 'Suspend' : 'Ban'}
          </Button>
        </>
      }
    >
      <div className={styles.formStack}>
        <p className={styles.muted}>
          {isSuspend
            ? 'Suspended agents stop routing. Reinstate manually or set an auto-expire below.'
            : 'Banned agents stop routing permanently. The row is kept so the audit metadata survives.'}
        </p>
        <label>
          <span>Reason (surfaced to the caller on a blocked send)</span>
          <textarea
            className={shared.textarea}
            rows={3}
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            placeholder="investigating runaway tool calls"
          />
        </label>
        {isSuspend && (
          <label>
            <span>Auto-reinstate at (optional)</span>
            <Input
              type="datetime-local"
              value={expiresAt}
              onChange={(e) => setExpiresAt(e.target.value)}
            />
          </label>
        )}
      </div>
    </Modal>
  )
}
