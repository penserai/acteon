import { useState } from 'react'
import { Play } from 'lucide-react'
import { useEvaluateRules } from '../api/hooks/useRulePlayground'
import { PageHeader } from '../components/layout/PageHeader'
import { Input } from '../components/ui/Input'
import { Button } from '../components/ui/Button'
import { useToast } from '../components/ui/useToast'
import { tryParseJson } from '../lib/format'
import type { EvaluateRulesResponse } from '../types'
import { PlaygroundResults } from './playground/PlaygroundResults'
import shared from '../styles/shared.module.css'
import styles from './RulePlayground.module.css'

export function RulePlayground() {
  const evaluateMutation = useEvaluateRules()
  const { toast } = useToast()

  // Form state
  const [provider, setProvider] = useState('email')
  const [actionType, setActionType] = useState('notification')
  const [payload, setPayload] = useState('{\n  "to": "user@example.com",\n  "subject": "Hello"\n}')
  const [metadata, setMetadata] = useState('{}')
  const [mockState, setMockState] = useState('{}')
  const [includeDisabled, setIncludeDisabled] = useState(false)
  const [evaluateAll, setEvaluateAll] = useState(false)
  const [evaluateAt, setEvaluateAt] = useState('')

  // Validation
  const [payloadError, setPayloadError] = useState('')
  const [metadataError, setMetadataError] = useState('')
  const [mockStateError, setMockStateError] = useState('')

  // Result
  const [result, setResult] = useState<EvaluateRulesResponse | null>(null)

  // Trace expansion
  const [expandedRows, setExpandedRows] = useState<Set<number>>(new Set())
  const [contextOpen, setContextOpen] = useState(false)

  const toggleRow = (idx: number) => {
    setExpandedRows((prev) => {
      const next = new Set(prev)
      if (next.has(idx)) next.delete(idx)
      else next.add(idx)
      return next
    })
  }

  const handleEvaluate = () => {
    // Parse and validate JSON fields
    const parsedPayload = tryParseJson(payload)
    if (!parsedPayload.ok) {
      setPayloadError(`Invalid JSON: ${parsedPayload.error}`)
      return
    }
    setPayloadError('')

    const parsedMetadata = tryParseJson(metadata)
    if (!parsedMetadata.ok) {
      setMetadataError(`Invalid JSON: ${parsedMetadata.error}`)
      return
    }
    setMetadataError('')

    const parsedMockState = tryParseJson(mockState)
    if (!parsedMockState.ok) {
      setMockStateError(`Invalid JSON: ${parsedMockState.error}`)
      return
    }
    setMockStateError('')

    // Coerce all values to strings (backend expects HashMap<String, String>).
    const toStringRecord = (obj: Record<string, unknown>): Record<string, string> =>
      Object.fromEntries(Object.entries(obj).map(([k, v]) => [k, String(v)]))

    const metaObj = toStringRecord(parsedMetadata.value)
    const mockObj = toStringRecord(parsedMockState.value)

    // datetime-local produces "YYYY-MM-DDTHH:mm"; append ":00Z" for RFC 3339.
    const evaluateAtRfc = evaluateAt ? `${evaluateAt}:00Z` : null

    evaluateMutation.mutate(
      {
        provider,
        action_type: actionType,
        payload: parsedPayload.value,
        metadata: Object.keys(metaObj).length > 0 ? metaObj : undefined,
        include_disabled: includeDisabled || undefined,
        evaluate_all: evaluateAll || undefined,
        evaluate_at: evaluateAtRfc,
        mock_state: Object.keys(mockObj).length > 0 ? mockObj : undefined,
      },
      {
        onSuccess: (res) => {
          setResult(res)
          setExpandedRows(new Set())
          setContextOpen(false)
        },
        onError: (e) => toast('error', 'Evaluation failed', (e as Error).message),
      },
    )
  }

  const isValid = provider && actionType

  return (
    <div>
      <PageHeader
        title="Rule Playground"
        subtitle="Evaluate rules against a test action without dispatching"
      />

      <div className={styles.container}>
        <div className={styles.layout}>
          {/* Form panel */}
          <div className={styles.formCard}>
            <div className={shared.formGrid}>
              <Input
                label="Provider *"
                value={provider}
                onChange={(e) => setProvider(e.target.value)}
                placeholder="email"
              />
              <Input
                label="Action Type *"
                value={actionType}
                onChange={(e) => setActionType(e.target.value)}
                placeholder="notification"
              />
            </div>

            <div>
              <label className={shared.textareaLabel}>Payload (JSON) *</label>
              <textarea
                value={payload}
                onChange={(e) => {
                  setPayload(e.target.value)
                  if (payloadError) setPayloadError('')
                }}
                className={styles.textarea}
              />
              {payloadError && <p className={styles.warningText}>{payloadError}</p>}
            </div>

            <div>
              <label className={shared.textareaLabel}>Metadata (JSON)</label>
              <textarea
                value={metadata}
                onChange={(e) => {
                  setMetadata(e.target.value)
                  if (metadataError) setMetadataError('')
                }}
                className={styles.textareaSmall}
              />
              {metadataError && <p className={styles.warningText}>{metadataError}</p>}
            </div>

            <div className={styles.toggleRow}>
              <label className={styles.checkboxLabel}>
                <input
                  type="checkbox"
                  checked={includeDisabled}
                  onChange={(e) => setIncludeDisabled(e.target.checked)}
                  className={styles.checkbox}
                />
                Include Disabled Rules
              </label>
              <label className={styles.checkboxLabel}>
                <input
                  type="checkbox"
                  checked={evaluateAll}
                  onChange={(e) => setEvaluateAll(e.target.checked)}
                  className={styles.checkbox}
                />
                Evaluate All Rules
              </label>
            </div>

            <Input
              label="Evaluate At (time-travel)"
              type="datetime-local"
              value={evaluateAt}
              onChange={(e) => setEvaluateAt(e.target.value)}
            />

            <div>
              <label className={shared.textareaLabel}>Mock State (JSON)</label>
              <textarea
                value={mockState}
                onChange={(e) => {
                  setMockState(e.target.value)
                  if (mockStateError) setMockStateError('')
                }}
                className={styles.textareaSmall}
              />
              {mockStateError && <p className={styles.warningText}>{mockStateError}</p>}
            </div>

            <div className={styles.submitContainer}>
              <Button
                icon={<Play className="h-3.5 w-3.5" />}
                loading={evaluateMutation.isPending}
                onClick={handleEvaluate}
                disabled={!isValid}
              >
                Evaluate
              </Button>
            </div>
          </div>

          {/* Results panel */}
          <div>
            <PlaygroundResults
              result={result}
              isPending={evaluateMutation.isPending}
              expandedRows={expandedRows}
              onToggleRow={toggleRow}
              contextOpen={contextOpen}
              onToggleContext={() => setContextOpen(!contextOpen)}
            />
          </div>
        </div>
      </div>
    </div>
  )
}
