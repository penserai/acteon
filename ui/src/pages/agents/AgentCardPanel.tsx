import { useEffect, useMemo, useState } from 'react'
import { Pencil, Plus, Trash2 } from 'lucide-react'
import {
  useBusAgentCard,
  useUpsertBusAgentCard,
  useDeleteBusAgentCard,
  type AgentCard,
} from '../../api/hooks/useBus'
import { Badge } from '../../components/ui/Badge'
import { Button } from '../../components/ui/Button'
import { Modal } from '../../components/ui/Modal'
import { DeleteConfirmModal } from '../../components/ui/DeleteConfirmModal'
import { EmptyState } from '../../components/ui/EmptyState'
import { Skeleton } from '../../components/ui/Skeleton'
import { useToast } from '../../components/ui/useToast'
import shared from '../../styles/shared.module.css'
import styles from '../Agents.module.css'

export function CardPanel({
  namespace,
  tenant,
  agentId,
  agentName,
}: {
  namespace: string
  tenant: string
  agentId: string
  agentName: string
}) {
  const { data: card, isLoading } = useBusAgentCard(agentId)
  const upsert = useUpsertBusAgentCard()
  const del = useDeleteBusAgentCard()
  const { toast } = useToast()
  const [editorOpen, setEditorOpen] = useState(false)
  const [deleteOpen, setDeleteOpen] = useState(false)

  if (isLoading) {
    return <Skeleton className="h-48 w-full mt-4" />
  }

  return (
    <div className={styles.section}>
      <div className={styles.sectionHeader}>
        <h3 className={styles.sectionTitle}>A2A AgentCard</h3>
        <div className={styles.headerActions}>
          {card ? (
            <>
              <Button
                variant="secondary"
                size="sm"
                icon={<Pencil className="h-3.5 w-3.5" />}
                onClick={() => setEditorOpen(true)}
              >
                Edit JSON
              </Button>
              <Button
                variant="ghost"
                size="sm"
                icon={<Trash2 className="h-3.5 w-3.5" />}
                onClick={() => setDeleteOpen(true)}
              >
                Delete
              </Button>
            </>
          ) : (
            <Button
              variant="primary"
              size="sm"
              icon={<Plus className="h-3.5 w-3.5" />}
              onClick={() => setEditorOpen(true)}
            >
              Create card
            </Button>
          )}
        </div>
      </div>

      {!card ? (
        <EmptyState
          title="No AgentCard published"
          description="An AgentCard makes this agent discoverable via the A2A /.well-known/agent-card endpoint. Create one with the button above."
        />
      ) : (
        <>
          <dl className={styles.metaGrid}>
            <dt className={styles.metaLabel}>name</dt><dd className={styles.metaValue}>{card.name}</dd>
            <dt className={styles.metaLabel}>version</dt><dd className={styles.metaValue}>{card.version}</dd>
            {card.description && (
              <>
                <dt className={styles.metaLabel}>description</dt>
                <dd className={styles.metaValue}>{card.description}</dd>
              </>
            )}
            <dt className={styles.metaLabel}>skills</dt>
            <dd className={styles.metaValue}>
              {(card.skills?.length ?? 0) === 0 ? (
                <span className={styles.muted}>none</span>
              ) : (
                <div className={styles.badgeRow}>
                  {card.skills!.map((s) => (
                    <Badge key={s.id} variant="info" size="sm">
                      {s.name}
                    </Badge>
                  ))}
                </div>
              )}
            </dd>
          </dl>
          <details className={`mt-3`}>
            <summary className={styles.muted}>Raw JSON</summary>
            <pre className={styles.cardJson}>{JSON.stringify(card, null, 2)}</pre>
          </details>
        </>
      )}

      <CardEditorModal
        open={editorOpen}
        onClose={() => setEditorOpen(false)}
        initial={card}
        defaults={{ namespace, tenant, agentId, agentName }}
        loading={upsert.isPending}
        onSubmit={(next) => {
          upsert.mutate(
            { agentId, card: next },
            {
              onSuccess: () => {
                toast('success', card ? 'Card updated' : 'Card created')
                setEditorOpen(false)
              },
              onError: (e) => toast('error', 'Save failed', (e as Error).message),
            },
          )
        }}
      />

      <DeleteConfirmModal
        open={deleteOpen}
        onClose={() => setDeleteOpen(false)}
        loading={del.isPending}
        title="Delete AgentCard"
        name={card?.name ?? agentId}
        warning="Removes this agent from A2A discovery. The agent record itself stays — only the card is deleted."
        onConfirm={() =>
          del.mutate(
            { agentId },
            {
              onSuccess: () => {
                toast('success', 'Card deleted')
                setDeleteOpen(false)
              },
              onError: (e) => toast('error', 'Delete failed', (e as Error).message),
            },
          )
        }
      />
    </div>
  )
}

function CardEditorModal({
  open,
  onClose,
  onSubmit,
  loading,
  initial,
  defaults,
}: {
  open: boolean
  onClose: () => void
  onSubmit: (card: AgentCard) => void
  loading: boolean
  initial: AgentCard | null | undefined
  defaults: { namespace: string; tenant: string; agentId: string; agentName: string }
}) {
  const seed = useMemo<AgentCard>(() => {
    if (initial) return initial
    const now = new Date().toISOString()
    return {
      agentId: defaults.agentId,
      namespace: defaults.namespace,
      tenant: defaults.tenant,
      name: defaults.agentName,
      version: '1.0.0',
      description: '',
      capabilities: {},
      skills: [],
      interfaces: [],
      // The server-side AgentCard requires camelCase createdAt /
      // updatedAt on every PUT. The handler stamps updatedAt fresh,
      // but createdAt has to come from the body.
      createdAt: now,
      updatedAt: now,
    }
  }, [initial, defaults])

  const [text, setText] = useState('')
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    // Defer to avoid the react-hooks/set-state-in-effect lint
    // (cascading renders); the editor reflows on the next tick.
    const t = setTimeout(() => {
      setText(JSON.stringify(seed, null, 2))
      setError(null)
    }, 0)
    return () => clearTimeout(t)
  }, [open, seed])

  function submit() {
    try {
      const parsed = JSON.parse(text) as AgentCard
      // Defensive: snap the identity fields back to the path-scoped
      // values so the server-side check_card_identity guard always
      // passes regardless of what the operator typed.
      parsed.agentId = defaults.agentId
      parsed.namespace = defaults.namespace
      parsed.tenant = defaults.tenant
      setError(null)
      onSubmit(parsed)
    } catch (e) {
      setError(`Invalid JSON: ${(e as Error).message}`)
    }
  }

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={initial ? 'Edit AgentCard' : 'Create AgentCard'}
      size="lg"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button onClick={submit} loading={loading} disabled={loading}>
            {initial ? 'Save' : 'Create'}
          </Button>
        </>
      }
    >
      <p className={styles.muted}>
        Identity is bound to the authenticated context and agent;
        edits to those fields are ignored. Server validates the full A2A schema on save.
      </p>
      <textarea
        className={shared.textarea}
        rows={20}
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      {error && <p className={styles.adminWarning}>{error}</p>}
    </Modal>
  )
}
