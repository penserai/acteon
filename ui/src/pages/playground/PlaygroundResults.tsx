import { ChevronDown, ChevronRight, AlertTriangle } from 'lucide-react'
import { JsonViewer } from '../../components/ui/JsonViewer'
import { formatDurationMicros } from '../../lib/format'
import type { EvaluateRulesResponse } from '../../types'
import { TraceRow } from './TraceRow'
import styles from '../RulePlayground.module.css'

function verdictClass(verdict: string): string {
  const v = verdict.toLowerCase()
  if (v === 'allow') return styles.verdictAllow
  if (v === 'deny') return styles.verdictDeny
  if (v === 'suppress') return styles.verdictSuppress
  if (v === 'modify') return styles.verdictModify
  return styles.verdictError
}

export function PlaygroundResults({
  result,
  isPending,
  expandedRows,
  onToggleRow,
  contextOpen,
  onToggleContext,
}: {
  result: EvaluateRulesResponse | null
  isPending: boolean
  expandedRows: Set<number>
  onToggleRow: (idx: number) => void
  contextOpen: boolean
  onToggleContext: () => void
}) {
  if (!result && !isPending) {
    return (
      <div className={styles.resultsCard}>
        <p className={styles.emptyResults}>
          Configure the action on the left and click Evaluate to see rule results.
        </p>
      </div>
    )
  }

  if (!result) return null

  return (
    <div className={styles.resultsCard}>
      <h2 className={styles.resultsTitle}>Results</h2>

      {/* Summary bar */}
      <div className={`${styles.summaryBar} ${verdictClass(result.verdict)}`}>
        <div>
          <span className={styles.verdictLabel}>Verdict</span>
          <div className={styles.verdictValue}>{result.verdict}</div>
        </div>
        {result.matched_rule && (
          <div className={styles.summaryItem}>
            Matched: <span className={styles.summaryItemValue}>{result.matched_rule}</span>
          </div>
        )}
        <div className={styles.summaryItem}>
          Evaluated: <span className={styles.summaryItemValue}>{result.total_rules_evaluated}</span>
        </div>
        <div className={styles.summaryItem}>
          Skipped: <span className={styles.summaryItemValue}>{result.total_rules_skipped}</span>
        </div>
        <div className={styles.summaryItem}>
          Time: <span className={styles.summaryItemValue}>{formatDurationMicros(result.evaluation_duration_us)}</span>
        </div>
      </div>

      {/* Error banner */}
      {result.has_errors && (
        <div className={styles.errorBanner}>
          <AlertTriangle className="h-4 w-4 flex-shrink-0" />
          Some rules encountered errors during evaluation. Check the trace below for details.
        </div>
      )}

      {/* Trace table */}
      {result.trace.length > 0 && (
        <div className={styles.traceSection}>
          <h3 className={styles.traceSectionTitle}>Rule Trace</h3>
          <table className={styles.traceTable}>
            <thead>
              <tr>
                <th></th>
                <th>Rule Name</th>
                <th>Pri</th>
                <th>Result</th>
                <th>Action</th>
                <th>Duration</th>
                <th>Source</th>
              </tr>
            </thead>
            <tbody>
              {result.trace.map((entry, idx) => (
                <TraceRow
                  key={idx}
                  entry={entry}
                  expanded={expandedRows.has(idx)}
                  onToggle={() => onToggleRow(idx)}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}

      {/* Context section */}
      <div className={styles.contextSection}>
        <div
          className={styles.contextHeader}
          onClick={onToggleContext}
        >
          <span>Context</span>
          {contextOpen
            ? <ChevronDown className="h-4 w-4" />
            : <ChevronRight className="h-4 w-4" />
          }
        </div>
        {contextOpen && (
          <div className={styles.contextBody}>
            <span className={styles.contextLabel}>Time</span>
            <div className={styles.payloadPre}>
              {JSON.stringify(result.context.time, null, 2)}
            </div>
            {result.context.effective_timezone && (
              <div className={styles.contextSpacing}>
                <span className={styles.contextLabel}>Timezone</span>
                <p>{result.context.effective_timezone}</p>
              </div>
            )}
            {result.context.environment_keys.length > 0 && (
              <div className={styles.contextSpacing}>
                <span className={styles.contextLabel}>Environment Keys</span>
                <p>{result.context.environment_keys.join(', ')}</p>
              </div>
            )}
            {result.context.accessed_state_keys && result.context.accessed_state_keys.length > 0 && (
              <div className={styles.contextSpacing}>
                <span className={styles.contextLabel}>Accessed State Keys</span>
                <p>{result.context.accessed_state_keys.join(', ')}</p>
              </div>
            )}
          </div>
        )}
      </div>

      {/* Modified Payload */}
      {result.verdict.toLowerCase() === 'modify' && result.modified_payload && (
        <div>
          <h3 className={styles.traceSectionTitle}>Modified Payload</h3>
          <div className={styles.payloadPre}>
            <JsonViewer data={result.modified_payload} />
          </div>
        </div>
      )}
    </div>
  )
}
