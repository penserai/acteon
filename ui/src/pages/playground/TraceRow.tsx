import { ChevronDown, ChevronRight } from 'lucide-react'
import { Badge } from '../../components/ui/Badge'
import { JsonViewer } from '../../components/ui/JsonViewer'
import { formatDurationMicros } from '../../lib/format'
import type { RuleTraceEntry } from '../../types'
import styles from '../RulePlayground.module.css'

function resultBadgeClass(result: RuleTraceEntry['result']): string {
  switch (result) {
    case 'matched': return `${styles.resultBadge} ${styles.resultMatched}`
    case 'not_matched': return `${styles.resultBadge} ${styles.resultNotMatched}`
    case 'skipped': return `${styles.resultBadge} ${styles.resultSkipped}`
    case 'error': return `${styles.resultBadge} ${styles.resultError}`
  }
}

export function TraceRow({ entry, expanded, onToggle }: {
  entry: RuleTraceEntry
  expanded: boolean
  onToggle: () => void
}) {
  return (
    <>
      <tr onClick={onToggle} className={styles.traceRowClickable}>
        <td>
          {expanded
            ? <ChevronDown className="h-3.5 w-3.5" />
            : <ChevronRight className="h-3.5 w-3.5" />
          }
        </td>
        <td className={styles.ruleNameCell}>{entry.rule_name}</td>
        <td className={styles.priorityCell}>{entry.priority}</td>
        <td>
          <span className={resultBadgeClass(entry.result)}>
            {entry.result.replace('_', ' ')}
          </span>
        </td>
        <td><Badge>{entry.action}</Badge></td>
        <td className={styles.durationCell}>{formatDurationMicros(entry.evaluation_duration_us)}</td>
        <td className={styles.sourceCell}>{entry.source}</td>
      </tr>
      {expanded && (
        <tr className={styles.traceDetailRow}>
          <td colSpan={7}>
            <div className={styles.traceDetailContent}>
              <div>
                <span className={styles.traceDetailLabel}>Condition: </span>
                {entry.condition_display}
              </div>
              <div>
                <span className={styles.traceDetailLabel}>Enabled: </span>
                {entry.enabled ? 'Yes' : 'No'}
              </div>
              {entry.description && (
                <div>
                  <span className={styles.traceDetailLabel}>Description: </span>
                  {entry.description}
                </div>
              )}
              {entry.skip_reason && (
                <div>
                  <span className={styles.traceDetailLabel}>Skip Reason: </span>
                  {entry.skip_reason}
                </div>
              )}
              {entry.error && (
                <div>
                  <span className={styles.traceDetailLabel}>Error: </span>
                  <span className={styles.resultError}>{entry.error}</span>
                </div>
              )}
              {entry.semantic_details && (
                <div className={styles.semanticSection}>
                  <div className={styles.semanticTitle}>Semantic Match</div>
                  <div className={styles.semanticGrid}>
                    <span className={styles.traceDetailLabel}>Topic</span>
                    <span className={styles.semanticValue}>{entry.semantic_details.topic}</span>
                    <span className={styles.traceDetailLabel}>Extracted Text</span>
                    <span className={styles.semanticValue}>{entry.semantic_details.extracted_text}</span>
                    <span className={styles.traceDetailLabel}>Similarity</span>
                    <span className={styles.semanticValue}>{(entry.semantic_details.similarity * 100).toFixed(1)}%</span>
                    <span className={styles.traceDetailLabel}>Threshold</span>
                    <span className={styles.semanticValue}>{(entry.semantic_details.threshold * 100).toFixed(1)}%</span>
                    <div className={styles.similarityBar}>
                      <div className={styles.similarityTrack}>
                        <div
                          className={`${styles.similarityFill} ${
                            entry.semantic_details.similarity >= entry.semantic_details.threshold
                              ? styles.similarityPass
                              : styles.similarityFail
                          }`}
                          style={{ width: `${Math.min(entry.semantic_details.similarity * 100, 100)}%` }}
                        />
                      </div>
                      <span className={styles.semanticValue}>
                        {entry.semantic_details.similarity >= entry.semantic_details.threshold ? 'pass' : 'fail'}
                      </span>
                    </div>
                  </div>
                </div>
              )}
              {entry.wasm_details && (
                <div className={styles.semanticSection}>
                  <div className={styles.semanticTitle}>WASM Plugin</div>
                  <div className={styles.semanticGrid}>
                    <span className={styles.traceDetailLabel}>Plugin</span>
                    <span className={styles.semanticValue}>{entry.wasm_details.plugin}</span>
                    <span className={styles.traceDetailLabel}>Function</span>
                    <span className={styles.semanticValue}>{entry.wasm_details.function}</span>
                    <span className={styles.traceDetailLabel}>Verdict</span>
                    <span className={styles.semanticValue}>{entry.wasm_details.verdict ? 'true (pass)' : 'false (fail)'}</span>
                    <span className={styles.traceDetailLabel}>Duration</span>
                    <span className={styles.semanticValue}>{entry.wasm_details.duration_us}us</span>
                    {entry.wasm_details.message && (
                      <>
                        <span className={styles.traceDetailLabel}>Message</span>
                        <span className={styles.semanticValue}>{entry.wasm_details.message}</span>
                      </>
                    )}
                    {entry.wasm_details.memory_used_bytes != null && (
                      <>
                        <span className={styles.traceDetailLabel}>Memory Used</span>
                        <span className={styles.semanticValue}>
                          {entry.wasm_details.memory_used_bytes >= 1_048_576
                            ? `${(entry.wasm_details.memory_used_bytes / 1_048_576).toFixed(1)} MB`
                            : `${(entry.wasm_details.memory_used_bytes / 1024).toFixed(0)} KB`}
                        </span>
                      </>
                    )}
                  </div>
                </div>
              )}
              {entry.modify_patch && (
                <div className={styles.traceDetailJsonSection}>
                  <span className={styles.traceDetailJsonLabel}>Modify Patch</span>
                  <div className={styles.traceDetailJsonPre}>
                    <JsonViewer data={entry.modify_patch} />
                  </div>
                </div>
              )}
              {entry.modified_payload_preview && (
                <div className={styles.traceDetailJsonSection}>
                  <span className={styles.traceDetailJsonLabel}>Modified Payload Preview</span>
                  <div className={styles.traceDetailJsonPre}>
                    <JsonViewer data={entry.modified_payload_preview} />
                  </div>
                </div>
              )}
            </div>
          </td>
        </tr>
      )}
    </>
  )
}
