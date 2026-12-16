import { useState } from 'react'
import { Plus, Trash2, Link } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Modal } from '../../components/ui/Modal'
import { parseLabels, labelsToText } from '../../lib/format'
import type { CreateProfileRequest, TemplateProfile } from '../../types'
import { type FieldEntry, emptyEntry, fieldsToEntries, entriesToFields } from './profileUtils'
import shared from '../../styles/shared.module.css'
import styles from '../Templates.module.css'

export function ProfileFormModal({
  open,
  onClose,
  onSubmit,
  loading,
  title,
  initial,
}: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateProfileRequest) => void
  loading: boolean
  title: string
  initial?: TemplateProfile
}) {
  const isEdit = !!initial

  const [name, setName] = useState(initial?.name ?? '')
  const [description, setDescription] = useState(initial?.description ?? '')
  const [labelsText, setLabelsText] = useState(
    initial?.labels ? labelsToText(initial.labels) : '',
  )
  const [fieldEntries, setFieldEntries] = useState<FieldEntry[]>(
    initial?.fields ? fieldsToEntries(initial.fields) : [emptyEntry()],
  )

  const addField = () => setFieldEntries((prev) => [...prev, emptyEntry()])

  const removeField = (idx: number) =>
    setFieldEntries((prev) => prev.filter((_, i) => i !== idx))

  const updateField = (idx: number, patch: Partial<FieldEntry>) =>
    setFieldEntries((prev) =>
      prev.map((entry, i) => (i === idx ? { ...entry, ...patch } : entry)),
    )

  const handleSubmit = () => {
    const labels = parseLabels(labelsText)
    onSubmit({
      name,
      fields: entriesToFields(fieldEntries),
      description: description || undefined,
      labels: Object.keys(labels).length > 0 ? labels : undefined,
    })
  }

  const isValid =
    name &&
    fieldEntries.some((e) => e.key.trim())

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={title}
      size="lg"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button
            loading={loading}
            onClick={handleSubmit}
            disabled={!isValid}
            icon={<Link className="h-3.5 w-3.5" />}
          >
            {isEdit ? 'Update' : 'Create'}
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>
        <div className={shared.formGrid}>
          <Input
            label="Name *"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="email-alert-profile"
            disabled={isEdit}
          />
          <Input
            label="Description"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="Brief description"
          />
        </div>

        <div className={shared.formGrid}>
        </div>

        {/* Dynamic field builder */}
        <div>
          <label className={shared.textareaLabel}>Fields *</label>
          <div className={styles.fieldBuilderList} role="list" aria-label="Profile fields">
            {fieldEntries.map((entry, idx) => (
              <div
                key={idx}
                className={styles.fieldRow}
                role="listitem"
              >
                {/* Field key */}
                <div className={styles.fieldRowKey}>
                  <Input
                    placeholder="field_name"
                    value={entry.key}
                    onChange={(e) => updateField(idx, { key: e.target.value })}
                    aria-label={`Field ${idx + 1} name`}
                  />
                </div>

                {/* Toggle between inline / $ref */}
                <div className={styles.fieldTypeToggle}>
                  <button
                    type="button"
                    className={styles.fieldTypeBadge}
                    onClick={() =>
                      updateField(idx, {
                        valueType: entry.valueType === 'inline' ? 'ref' : 'inline',
                      })
                    }
                    aria-label={`Toggle field ${idx + 1} type (current: ${entry.valueType})`}
                    title="Click to toggle between inline value and template reference"
                  >
                    {entry.valueType === 'ref' ? '$ref' : 'inline'}
                  </button>
                </div>

                {/* Value input */}
                <div className={styles.fieldRowValue}>
                  {entry.valueType === 'ref' ? (
                    <Input
                      placeholder="template-name"
                      value={entry.refValue}
                      onChange={(e) => updateField(idx, { refValue: e.target.value })}
                      aria-label={`Field ${idx + 1} template reference`}
                    />
                  ) : (
                    <Input
                      placeholder="inline value or {{variable}}"
                      value={entry.inlineValue}
                      onChange={(e) =>
                        updateField(idx, { inlineValue: e.target.value })
                      }
                      aria-label={`Field ${idx + 1} inline value`}
                    />
                  )}
                </div>

                {/* Remove field */}
                <Button
                  variant="ghost"
                  size="sm"
                  icon={<Trash2 className="h-3.5 w-3.5" />}
                  onClick={() => removeField(idx)}
                  aria-label={`Remove field ${idx + 1}`}
                  disabled={fieldEntries.length === 1}
                />
              </div>
            ))}
          </div>

          <div className={styles.addFieldButton}>
            <Button
              variant="secondary"
              size="sm"
              icon={<Plus className="h-3.5 w-3.5" />}
              onClick={addField}
            >
              Add Field
            </Button>
          </div>
        </div>

        <div>
          <label className={shared.textareaLabel} htmlFor="profile-labels">
            Labels (key=value, one per line)
          </label>
          <textarea
            id="profile-labels"
            className={styles.textareaShort}
            value={labelsText}
            onChange={(e) => setLabelsText(e.target.value)}
            placeholder={"team=platform\nenv=prod"}
          />
        </div>
      </div>
    </Modal>
  )
}
