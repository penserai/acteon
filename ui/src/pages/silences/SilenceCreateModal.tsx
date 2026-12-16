import { useState } from 'react'
import { BellOff, Plus, Trash2 } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { Modal } from '../../components/ui/Modal'
import type { CreateSilenceRequest, SilenceMatcher, SilenceMatchOp } from '../../types'
import { DURATION_PRESETS, OP_OPTIONS } from './silenceHelpers'
import shared from '../../styles/shared.module.css'
import styles from '../Silences.module.css'

export function SilenceCreateModal({
  open,
  onClose,
  onSubmit,
  loading,
}: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateSilenceRequest) => void
  loading: boolean
}) {
  const [comment, setComment] = useState('')
  const [duration, setDuration] = useState('3600')
  const [matchers, setMatchers] = useState<SilenceMatcher[]>([
    { name: '', value: '', op: 'equal' },
  ])

  const handleMatcherChange = (index: number, patch: Partial<SilenceMatcher>) => {
    setMatchers((prev) =>
      prev.map((m, i) => (i === index ? { ...m, ...patch } : m)),
    )
  }

  const addMatcher = () =>
    setMatchers((prev) => [...prev, { name: '', value: '', op: 'equal' }])

  const removeMatcher = (index: number) =>
    setMatchers((prev) => prev.filter((_, i) => i !== index))

  const reset = () => {
    setComment('')
    setDuration('3600')
    setMatchers([{ name: '', value: '', op: 'equal' }])
  }

  const handleClose = () => {
    reset()
    onClose()
  }

  const validMatchers = matchers.filter((m) => m.name.trim() !== '')
  const isValid =
    comment.trim() !== '' &&
    validMatchers.length > 0 &&
    Number.parseInt(duration, 10) > 0

  return (
    <Modal
      open={open}
      onClose={handleClose}
      title="Create silence"
      size="lg"
      footer={
        <>
          <Button variant="secondary" onClick={handleClose}>
            Cancel
          </Button>
          <Button
            loading={loading}
            disabled={!isValid}
            icon={<BellOff className="h-3.5 w-3.5" />}
            onClick={() =>
              onSubmit({
                comment: comment.trim(),
                duration_seconds: Number.parseInt(duration, 10),
                matchers: validMatchers,
              })
            }
          >
            Silence
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>

        <Select
          label="Duration *"
          value={duration}
          onChange={(e) => setDuration(e.target.value)}
          options={DURATION_PRESETS.map((p) => ({
            value: String(p.value),
            label: p.label,
          }))}
        />

        <Input
          label="Comment *"
          value={comment}
          onChange={(e) => setComment(e.target.value)}
          placeholder="canary deploy, expected 5xx"
        />

        <div>
          <div className={shared.textareaLabel}>Matchers (AND) *</div>
          <div className={styles.matcherList}>
            {matchers.map((m, i) => (
              <div key={i} className={styles.matcherRow}>
                <div className={styles.matcherRowInput}>
                  <Input
                    value={m.name}
                    onChange={(e) => handleMatcherChange(i, { name: e.target.value })}
                    placeholder="label name (e.g. severity)"
                  />
                </div>
                <Select
                  value={m.op}
                  onChange={(e) =>
                    handleMatcherChange(i, { op: e.target.value as SilenceMatchOp })
                  }
                  options={OP_OPTIONS}
                />
                <div className={styles.matcherRowInput}>
                  <Input
                    value={m.value}
                    onChange={(e) =>
                      handleMatcherChange(i, { value: e.target.value })
                    }
                    placeholder={
                      m.op === 'regex' || m.op === 'not_regex'
                        ? 'regex pattern'
                        : 'value'
                    }
                  />
                </div>
                {matchers.length > 1 && (
                  <Button
                    variant="ghost"
                    size="sm"
                    icon={<Trash2 className="h-3.5 w-3.5" />}
                    onClick={() => removeMatcher(i)}
                    aria-label="Remove matcher"
                  />
                )}
              </div>
            ))}
          </div>
          <div className={styles.addMatcherSpacing}>
            <Button
              variant="secondary"
              size="sm"
              icon={<Plus className="h-3.5 w-3.5" />}
              onClick={addMatcher}
            >
              Add matcher
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  )
}
