import { useState } from 'react'
import { useIdentity } from '../api/hooks/useIdentity'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { Plus, Pencil, Trash2 } from 'lucide-react'
import {
  useQuotas,
  useQuota,
  useQuotaUsage,
  useCreateQuota,
  useUpdateQuota,
  useDeleteQuota,
} from '../api/hooks/useQuotas'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { Input } from '../components/ui/Input'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { Drawer } from '../components/ui/Drawer'
import { useToast } from '../components/ui/useToast'
import type { QuotaPolicy, UpdateQuotaRequest } from '../types'
import { windowLabel, behaviorLabel, behaviorVariant } from './quotas/quotaHelpers'
import { QuotaFormModal } from './quotas/QuotaFormModal'
import { QuotaDetailView } from './quotas/QuotaDetailView'
import shared from '../styles/shared.module.css'
import styles from './Quotas.module.css'

// ---- Progress bar component ----

function UsageBar({ used, limit }: { used: number; limit: number }) {
  const pct = limit > 0 ? Math.min((used / limit) * 100, 100) : 0
  const colorClass = pct > 90
    ? styles.progressRed
    : pct > 75
      ? styles.progressYellow
      : styles.progressGreen

  return (
    <div className={styles.usageCell}>
      <div className={styles.progressBar}>
        <div
          className={`${styles.progressFill} ${colorClass}`}
          style={{ width: `${pct}%` }}
        />
      </div>
      <span className={styles.usageText}>
        {used.toLocaleString()}/{limit.toLocaleString()}
      </span>
    </div>
  )
}

// ---- Column definition ----

interface QuotaRow extends QuotaPolicy {
  _used?: number
}

const col = createDataTableColumnHelper<QuotaRow>()

// ---- Component ----

export function Quotas() {
  const identity = useIdentity()
  if (identity.error) return <p role="alert">{identity.error.message}</p>
  if (!identity.data) return <p>Loading quotas…</p>
  return <QuotasContent key={JSON.stringify(identity.data)} />
}

function QuotasContent() {
  const { toast } = useToast()

  const [history, setHistory] = useState<string[]>([])
  const cursor = history.at(-1)

  // Filter state
  const [providerFilter, setProviderFilter] = useState('')
  const [principalFilter, setPrincipalFilter] = useState('')

  // Create modal
  const [showCreate, setShowCreate] = useState(false)

  // Edit modal
  const [editTarget, setEditTarget] = useState<QuotaPolicy | null>(null)

  // Detail drawer
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [detailTab, setDetailTab] = useState('overview')

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = useState<QuotaPolicy | null>(null)

  // Data
  const { data, isPending: isLoading, isFetching, error, refetch } = useQuotas({
    provider: providerFilter.trim() || undefined,
    principal: principalFilter.trim() || undefined,
    cursor,
  }, history.length)

  const { data: selectedQuota } = useQuota(selectedId ?? undefined)
  const { data: selectedUsage } = useQuotaUsage(selectedId ?? undefined)

  // Mutations
  const createMutation = useCreateQuota()
  const updateMutation = useUpdateQuota()
  const deleteMutation = useDeleteQuota()

  const handleDelete = () => {
    if (!deleteTarget) return
    deleteMutation.mutate(deleteTarget.id, {
      onSuccess: () => {
        toast('success', 'Quota deleted')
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
    col.accessor('principal', {
      header: 'Principal',
      cell: (info) => (
        <span className={shared.detailValue}>{info.getValue() ?? '*'}</span>
      ),
    }),
    col.accessor('max_actions', {
      header: 'Limit',
      cell: (info) => <span className={shared.detailValue}>{info.getValue().toLocaleString()}</span>,
    }),
    col.accessor('window', {
      header: 'Window',
      cell: (info) => windowLabel(info.getValue()),
    }),
    col.display({
      id: 'usage',
      header: 'Usage',
      cell: (info) => {
        const row = info.row.original
        return <UsageBar used={row._used ?? 0} limit={row.max_actions} />
      },
    }),
    col.accessor('overage_behavior', {
      header: 'Behavior',
      cell: (info) => (
        <Badge variant={behaviorVariant(info.getValue())}>
          {behaviorLabel(info.getValue())}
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
        title="Quotas"
        subtitle="Rate-based quota policies to limit actions per tenant"
        actions={
          <Button
            icon={<Plus className="h-3.5 w-3.5" />}
            onClick={() => setShowCreate(true)}
          >
            Create Quota
          </Button>
        }
      />

      <div className={shared.filterBar}>
        <Input
          placeholder="Provider (or `generic`)"
          value={providerFilter}
          onChange={(e) => { setProviderFilter(e.target.value); setHistory([]) }}
        />
        <Input
          placeholder="Principal (or `any`)"
          value={principalFilter}
          onChange={(e) => { setPrincipalFilter(e.target.value); setHistory([]) }}
        />
      </div>

      <div className={shared.filterBar}>
        <Button variant="secondary" disabled={isFetching} onClick={() => { setHistory([]); if (!cursor) void refetch() }}>Restart list</Button>
        <Button variant="secondary" disabled={!history.length || isFetching} onClick={() => setHistory(pages => pages.slice(0, -1))}>Previous page</Button>
        <Button variant="secondary" disabled={!data?.next_cursor || isFetching || !!error} onClick={() => { const next = data?.next_cursor; if (next) setHistory(pages => [...pages, next]) }}>Next page</Button>
        <span>Quotas on this page: {data?.count ?? 0}</span>
      </div>
      {error && <p role="alert">Unable to load quotas: {error.message}</p>}
      {data?.next_cursor && !data.quotas.length && <p role="status">No matching quotas on this page. Continue to the next page.</p>}
      {!error && <DataTable
        data={data?.quotas ?? []}
        columns={columns}
        loading={isLoading}
        onRowClick={(row) => {
          setSelectedId(row.id)
          setDetailTab('overview')
        }}
        emptyTitle={data?.next_cursor ? 'More pages available' : 'No quotas on this page'}
        emptyDescription={data?.next_cursor ? 'Continue to finish discovery.' : 'Restart the list to include recently added policies.'}
      />}

      {/* Create modal */}
      {showCreate && (
        <QuotaFormModal
          open
          onClose={() => setShowCreate(false)}
          onSubmit={(req) => {
            createMutation.mutate(req, {
              onSuccess: (res) => {
                toast('success', 'Quota created', `ID: ${res.id}`)
                setShowCreate(false)
                setHistory([])
              },
              onError: (e) => toast('error', 'Create failed', (e as Error).message),
            })
          }}
          loading={createMutation.isPending}
          title="Create Quota"
        />
      )}

      {/* Edit modal */}
      <QuotaFormModal
        key={editTarget?.id ?? 'edit-closed'}
        open={!!editTarget}
        onClose={() => setEditTarget(null)}
        onSubmit={(req) => {
          if (!editTarget) return
          const body: UpdateQuotaRequest = {
            max_actions: req.max_actions,
            window: req.window,
            overage_behavior: req.overage_behavior,
            enabled: req.enabled,
            per_principal: req.per_principal,
            description: req.description,
            labels: req.labels,
          }
          updateMutation.mutate({ id: editTarget.id, body }, {
            onSuccess: () => {
              toast('success', 'Quota updated')
              setEditTarget(null)
            },
            onError: (e) => toast('error', 'Update failed', (e as Error).message),
          })
        }}
        loading={updateMutation.isPending}
        title="Edit Quota"
        initial={editTarget ?? undefined}
      />

      {/* Detail drawer */}
      <Drawer
        open={!!selectedId}
        onClose={() => setSelectedId(null)}
        title={selectedQuota?.description || `Quota ${selectedId?.slice(0, 12) ?? ''}`}
        wide
      >
        {selectedQuota && (
          <QuotaDetailView
            quota={selectedQuota}
            usage={selectedUsage ?? null}
            tab={detailTab}
            onTabChange={setDetailTab}
            onEdit={() => {
              setEditTarget(selectedQuota)
            }}
            onDelete={() => {
              setDeleteTarget(selectedQuota)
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
        title="Delete Quota"
        name={deleteTarget ? `${deleteTarget.tenant}/${deleteTarget.namespace}` : ''}
      />
    </div>
  )
}
