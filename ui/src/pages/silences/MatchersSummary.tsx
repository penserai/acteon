import type { SilenceMatcher } from '../../types'
import { OP_LABEL } from './silenceHelpers'
import styles from '../Silences.module.css'

export function MatchersSummary({ matchers }: { matchers: SilenceMatcher[] }) {
  return (
    <div className={styles.matchersSummary}>
      {matchers.map((m, i) => (
        <span key={i} className={styles.matcherPill}>
          <span>{m.name}</span>
          <span className={styles.matcherOp}>{OP_LABEL[m.op]}</span>
          <span>"{m.value}"</span>
        </span>
      ))}
    </div>
  )
}
