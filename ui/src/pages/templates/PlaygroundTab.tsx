import { CursorPagination } from '../../components/ui/CursorPagination'
import { useState, useCallback } from 'react'
import { Play, AlertTriangle } from 'lucide-react'
import {
  useTemplateProfiles,
  useRenderPreview,
} from '../../api/hooks/useTemplates'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { useToast } from '../../components/ui/useToast'
import { tryParseJson } from '../../lib/format'
import type { RenderPreviewResponse } from '../../types'
import shared from '../../styles/shared.module.css'
import styles from '../Templates.module.css'

export function PlaygroundTab() {
  const { toast } = useToast()
  const renderMutation = useRenderPreview()

  // Form state
  const [profile, setProfile] = useState('')
  const [payload, setPayload] = useState('{\n  "name": "Jane Doe",\n  "email": "jane@example.com",\n  "amount": 99.50\n}')

  // Validation
  const [payloadError, setPayloadError] = useState('')

  // Result
  const [result, setResult] = useState<RenderPreviewResponse | null>(null)
  const [renderError, setRenderError] = useState('')

  // Load available profiles for the selected scope
  const [history, setHistory] = useState<string[]>([])
  const { data: profilesData, error: profilesError, isFetching, refetch } = useTemplateProfiles(history.at(-1), history.length)
  const availableProfiles = profilesData?.profiles ?? []

  const handleRender = useCallback(() => {
    setRenderError('')
    setResult(null)

    if (!profile.trim()) {
      toast('error', 'Profile name is required')
      return
    }

    const parsed = tryParseJson(payload)
    if (!parsed.ok) {
      setPayloadError(parsed.error)
      return
    }
    setPayloadError('')

    renderMutation.mutate(
      {
        profile: profile.trim(),
        payload: parsed.value,
      },
      {
        onSuccess: (data) => {
          setResult(data)
          setRenderError('')
        },
        onError: (e) => {
          setRenderError((e as Error).message)
          toast('error', 'Render failed', (e as Error).message)
        },
      },
    )
  }, [profile, payload, renderMutation, toast])

  const isValid = profile.trim() && !payloadError

  return (
    <div className={styles.playgroundContainer}>
      <div className={styles.playgroundLayout}>
        {/* Left: form inputs */}
        <div className={styles.playgroundCard}>
          <h3 className={styles.playgroundCardTitle}>Configuration</h3>

          <div className={shared.formGrid}>
          </div>

          <div>
            <label className={shared.textareaLabel} htmlFor="playground-profile">
              Profile
            </label>
            <Input
              id="playground-profile"
              list="playground-profiles"
              value={profile}
              onChange={(e) => setProfile(e.target.value)}
              placeholder="Enter or choose a profile name"
            />
            <datalist id="playground-profiles">
              {!profilesError && availableProfiles.map(p => <option key={p.id} value={p.name}>{p.description ?? p.name}</option>)}
            </datalist>
            <p>Enter a profile name or browse suggestions. Your selection is kept while paging.</p>
            <CursorPagination label="Profiles" history={history} setHistory={setHistory} page={profilesData} error={profilesError} fetching={isFetching} restart={() => { setHistory([]); void refetch() }} />
          </div>

          <div>
            <label className={shared.textareaLabel} htmlFor="playground-payload">
              Payload (JSON variables)
            </label>
            <textarea
              id="playground-payload"
              className={styles.playgroundTextarea}
              value={payload}
              onChange={(e) => {
                setPayload(e.target.value)
                if (payloadError) {
                  const check = tryParseJson(e.target.value)
                  if (check.ok) setPayloadError('')
                }
              }}
              spellCheck={false}
            />
            {payloadError && (
              <p className={styles.validationError}>{payloadError}</p>
            )}
          </div>

          <div className={styles.playgroundSubmit}>
            <Button
              icon={<Play className="h-3.5 w-3.5" />}
              onClick={handleRender}
              loading={renderMutation.isPending}
              disabled={!isValid}
            >
              Render Preview
            </Button>
          </div>
        </div>

        {/* Right: results */}
        <div className={styles.playgroundCard}>
          <h3 className={styles.playgroundCardTitle}>Rendered Output</h3>

          {renderError && (
            <div className={styles.playgroundError}>
              <AlertTriangle className="h-4 w-4 flex-none" />
              <span>{renderError}</span>
            </div>
          )}

          {result && Object.keys(result.rendered).length > 0 ? (
            <div className={styles.renderedFields} role="list" aria-label="Rendered fields">
              {Object.entries(result.rendered).map(([field, value]) => (
                <div key={field} className={styles.renderedField} role="listitem">
                  <div className={styles.renderedFieldHeader}>
                    <span className={styles.renderedFieldName}>{field}</span>
                  </div>
                  <pre className={styles.renderedFieldValue}>{value}</pre>
                </div>
              ))}
            </div>
          ) : !renderError ? (
            <p className={styles.playgroundEmpty}>
              Select a profile and provide payload variables, then click
              &quot;Render Preview&quot; to see the rendered output for each field.
            </p>
          ) : null}
        </div>
      </div>
    </div>
  )
}
