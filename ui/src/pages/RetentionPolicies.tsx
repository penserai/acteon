import { useState } from 'react'
import { useIdentity } from '../api/hooks/useIdentity'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { Plus, Pencil, Trash2 } from 'lucide-react'
import {
  useRetentionPolicies,
  useRetentionPolicy,
  useCreateRetention,
  useUpdateRetention,
  useDeleteRetention,
} from '../api/hooks/useRetention'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { Drawer } from '../components/ui/Drawer'
import { useToast } from '../components/ui/useToast'
import { formatDurationSeconds } from '../lib/format'
import type { RetentionPolicy, UpdateRetentionRequest } from '../types'
import { RetentionFormModal } from './retention/RetentionFormModal'
import { RetentionDetailView } from './retention/RetentionDetailView'
import shared from '../styles/shared.module.css'
import styles from './RetentionPolicies.module.css'

const col = createDataTableColumnHelper<RetentionPolicy>()

export function RetentionPolicies() {
  const identity = useIdentity()
  if (identity.error) return <p role="alert">{identity.error.message}</p>
  if (!identity.data) return <p>Loading retention policies…</p>
  return <RetentionPoliciesContent key={JSON.stringify(identity.data)} />
}

function RetentionPoliciesContent() {
  const { toast } = useToast()

  const [history, setHistory] = useState<(string | undefined)[]>([])
  const cursor = history.at(-1)

  // Create modal
  const [showCreate, setShowCreate] = useState(false)

  // Edit modal
  const [editTarget, setEditTarget] = useState<RetentionPolicy | null>(null)

  // Detail drawer
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [detailTab, setDetailTab] = useState('overview')

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = useState<RetentionPolicy | null>(null)

  // Data
  const { data, isPending: isLoading, isFetching, error, refetch } = useRetentionPolicies(cursor, history.length)

  const { data: selectedPolicy } = useRetentionPolicy(selectedId ?? undefined)

  // Mutations
  const createMutation = useCreateRetention()
  const updateMutation = useUpdateRetention()
  const deleteMutation = useDeleteRetention()

  const handleDelete = () => {
    if (!deleteTarget) return
    deleteMutation.mutate(deleteTarget.id, {
      onSuccess: () => {
        toast('success', 'Retention policy deleted')
        setDeleteTarget(null)
        setHistory([])
        if (selectedId === deleteTarget.id) setSelectedId(null)
      },
      onError: (e) => toast('error', 'Delete failed', (e as Error).message),
    })
  }

  const columns = [
    col.accessor('tenant', {
      header: 'Tenant',
      cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
    }),
    col.accessor('namespace', {
      header: 'Namespace',
      cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
    }),
    col.accessor('audit_ttl_seconds', {
      header: 'Audit TTL',
      cell: (info) => <span className={styles.ttlValue}>{formatDurationSeconds(info.getValue())}</span>,
    }),
    col.accessor('state_ttl_seconds', {
      header: 'State TTL',
      cell: (info) => <span className={styles.ttlValue}>{formatDurationSeconds(info.getValue())}</span>,
    }),
    col.accessor('event_ttl_seconds', {
      header: 'Event TTL',
      cell: (info) => <span className={styles.ttlValue}>{formatDurationSeconds(info.getValue())}</span>,
    }),
    col.accessor('compliance_hold', {
      header: 'Compliance Hold',
      cell: (info) => (
        <Badge variant={info.getValue() ? 'warning' : 'neutral'}>
          {info.getValue() ? 'Enabled' : 'Disabled'}
        </Badge>
      ),
    }),
    col.accessor('enabled', {
      header: 'Status',
      cell: (info) => (
        <Badge variant={info.getValue() ? 'success' : 'warning'}>
          {info.getValue() ? 'Enabled' : 'Disabled'}
        </Badge>
      ),
    }),
    col.display({
      id: 'actions',
      header: 'Actions',
      cell: (info) => {
        const row = info.row.original
        return (
          <div
            className={shared.actionsCell}
            onClick={(e) => e.stopPropagation()}
            role="group"
            aria-label="Row actions"
          >
            <Button
              variant="ghost"
              size="sm"
              icon={<Pencil className="h-3.5 w-3.5" />}
              onClick={() => setEditTarget(row)}
              aria-label="Edit"
            >
              Edit
            </Button>
            <Button
              variant="ghost"
              size="sm"
              icon={<Trash2 className="h-3.5 w-3.5" />}
              onClick={() => setDeleteTarget(row)}
              aria-label="Delete"
            >
              Delete
            </Button>
          </div>
        )
      },
    }),
  ]

  return (
    <div>
      <PageHeader
        title="Data Retention Policies"
        subtitle="Configure TTL and retention rules for audit logs, state, and events"
        actions={
          <Button
            icon={<Plus className="h-3.5 w-3.5" />}
            onClick={() => setShowCreate(true)}
          >
            Create Policy
          </Button>
        }
      />

      <div className={shared.filterBar}>
        <Button variant="secondary" disabled={isFetching} onClick={() => { setHistory([]); if (!cursor) void refetch() }}>Restart list</Button>
        <Button variant="secondary" disabled={!history.length || isFetching} onClick={() => setHistory(pages => pages.slice(0, -1))}>Previous page</Button>
        <Button variant="secondary" disabled={!data?.next_cursor || isFetching || !!error} onClick={() => setHistory(pages => [...pages, data?.next_cursor ?? undefined])}>Next page</Button>
        <span>{data?.count ?? 0} policies on this page</span>
      </div>
      {error && <p role="alert">Unable to load retention policies: {error.message}</p>}
      {data?.next_cursor && !data.policies.length && <p role="status">No policies on this page. Continue to the next page.</p>}

      {!error && <DataTable
        data={data?.policies ?? []}
        columns={columns}
        loading={isLoading}
        onRowClick={(row) => {
          setSelectedId(row.id)
          setDetailTab('overview')
        }}
        emptyTitle={data?.next_cursor ? 'More pages available' : 'No retention policies on this page'}
        emptyDescription={data?.next_cursor ? 'Continue to the next page to finish discovery.' : 'Restart the list to include recently added policies.'}
      />}

      {/* Create modal */}
      <RetentionFormModal
        open={showCreate}
        onClose={() => setShowCreate(false)}
        onSubmit={(req) => {
          createMutation.mutate(req, {
            onSuccess: (res) => {
              toast('success', 'Retention policy created', `ID: ${res.id}`)
              setShowCreate(false)
              setHistory([])
            },
            onError: (e) => toast('error', 'Create failed', (e as Error).message),
          })
        }}
        loading={createMutation.isPending}
        title="Create Retention Policy"
      />

      {/* Edit modal */}
      <RetentionFormModal
        open={!!editTarget}
        onClose={() => setEditTarget(null)}
        onSubmit={(req) => {
          if (!editTarget) return
          const body: UpdateRetentionRequest = {
            audit_ttl_seconds: req.audit_ttl_seconds,
            state_ttl_seconds: req.state_ttl_seconds,
            event_ttl_seconds: req.event_ttl_seconds,
            timeline_ttl_seconds: req.timeline_ttl_seconds,
            cdc_ledger_ttl_seconds: req.cdc_ledger_ttl_seconds,
            cdc_archive_ttl_seconds: req.cdc_archive_ttl_seconds,
            compliance_hold: req.compliance_hold,
            enabled: req.enabled,
            description: req.description,
            labels: req.labels,
          }
          updateMutation.mutate({ id: editTarget.id, body }, {
            onSuccess: () => {
              toast('success', 'Retention policy updated')
              setEditTarget(null)
              setHistory([])
            },
            onError: (e) => toast('error', 'Update failed', (e as Error).message),
          })
        }}
        loading={updateMutation.isPending}
        title="Edit Retention Policy"
        initial={editTarget ?? undefined}
      />

      {/* Detail drawer */}
      <Drawer
        open={!!selectedId}
        onClose={() => setSelectedId(null)}
        title={selectedPolicy?.description || `Retention Policy ${selectedId?.slice(0, 12) ?? ''}`}
        wide
      >
        {selectedPolicy && (
          <RetentionDetailView
            policy={selectedPolicy}
            tab={detailTab}
            onTabChange={setDetailTab}
            onEdit={() => {
              setEditTarget(selectedPolicy)
            }}
            onDelete={() => {
              setDeleteTarget(selectedPolicy)
            }}
          />
        )}
      </Drawer>

      {/* Delete confirmation modal */}
      <DeleteConfirmModal
        open={!!deleteTarget}
        onClose={() => setDeleteTarget(null)}
        onConfirm={handleDelete}
        loading={deleteMutation.isPending}
        title="Delete Retention Policy"
        name={deleteTarget ? `${deleteTarget.tenant}/${deleteTarget.namespace}` : ''}
      />
    </div>
  )
}
