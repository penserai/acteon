import { Pencil, Trash2 } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { relativeTime } from '../../lib/format'
import type { TemplateProfile } from '../../types'
import shared from '../../styles/shared.module.css'
import styles from '../Templates.module.css'

export function ProfileDetailView({
  profile,
  onEdit,
  onDelete,
}: {
  profile: TemplateProfile
  onEdit: () => void
  onDelete: () => void
}) {
  return (
    <div>
      <div className={styles.detailContent}>
        {(
          [
            ['ID', profile.id],
            ['Name', profile.name],
            ['Namespace', profile.namespace],
            ['Tenant', profile.tenant],
            ['Description', profile.description ?? '-'],
            ['Fields', String(Object.keys(profile.fields).length)],
            ['Created', relativeTime(profile.created_at)],
            ['Updated', relativeTime(profile.updated_at)],
          ] as [string, string][]
        ).map(([k, v]) => (
          <div key={k} className={shared.detailRow}>
            <span className={shared.detailLabel}>{k}</span>
            <span className={styles.detailValueWrap}>{v}</span>
          </div>
        ))}
      </div>

      {profile.labels && Object.keys(profile.labels).length > 0 && (
        <div>
          <h2 className={shared.sectionTitle}>Labels</h2>
          <div className={styles.detailContent}>
            {Object.entries(profile.labels).map(([k, v]) => (
              <div key={k} className={shared.detailRow}>
                <span className={shared.detailLabel}>{k}</span>
                <span className={shared.detailValue}>{v}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      <h2 className={shared.sectionTitle}>Fields</h2>
      <div className={styles.fieldsList} role="list" aria-label="Profile fields">
        {Object.entries(profile.fields).map(([key, val]) => {
          const isRef = typeof val !== 'string'
          return (
            <div key={key} className={styles.fieldsEntry} role="listitem">
              <span className={styles.fieldsKey}>{key}</span>
              {isRef ? (
                <span className={styles.refBadge} aria-label={`Template reference: ${(val as { $ref: string }).$ref}`}>
                  $ref: {(val as { $ref: string }).$ref}
                </span>
              ) : (
                <span className={styles.fieldsValue}>{val as string}</span>
              )}
            </div>
          )
        })}
      </div>

      <div className={shared.actionButtons}>
        <Button
          variant="secondary"
          size="sm"
          icon={<Pencil className="h-3.5 w-3.5" />}
          onClick={onEdit}
        >
          Edit
        </Button>
        <Button
          variant="danger"
          size="sm"
          icon={<Trash2 className="h-3.5 w-3.5" />}
          onClick={onDelete}
        >
          Delete
        </Button>
      </div>
    </div>
  )
}
