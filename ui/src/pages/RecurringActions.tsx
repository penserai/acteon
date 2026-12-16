import { useState } from 'react'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { Plus, Pause, Play, Trash2 } from 'lucide-react'
import {
  useRecurringActions,
  useRecurringAction,
  useCreateRecurring,
  useDeleteRecurring,
  usePauseRecurring,
  useResumeRecurring,
} from '../api/hooks/useRecurring'
import { useIdentity } from '../api/hooks/useIdentity'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { CursorPagination } from '../components/ui/CursorPagination'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { Select } from '../components/ui/Select'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { Drawer } from '../components/ui/Drawer'
import { useToast } from '../components/ui/useToast'
import { relativeTime } from '../lib/format'
import type { RecurringActionSummary } from '../types'
import { describeCron, statusLabel, statusVariant } from './recurring/recurringHelpers'
import { CreateRecurringModal } from './recurring/CreateRecurringModal'
import { RecurringDetailView } from './recurring/RecurringDetailView'
import shared from '../styles/shared.module.css'
import styles from './RecurringActions.module.css'

const col = createDataTableColumnHelper<RecurringActionSummary>()

export function RecurringActions() {
  const { data: identity } = useIdentity()
  return <RecurringActionsContent key={JSON.stringify(identity)} />
}

function RecurringActionsContent() {
  const { toast } = useToast()

  // Filter & pagination state
  const [statusFilter, setStatusFilter] = useState('')
  const [history, setHistory] = useState<string[]>([])

  // Create modal
  const [showCreate, setShowCreate] = useState(false)

  // Detail drawer
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [detailTab, setDetailTab] = useState('overview')

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = useState<RecurringActionSummary | null>(null)

  // Data
  const { data, isLoading, isFetching, error, refetch } = useRecurringActions(
    {
      status: statusFilter || undefined,
      cursor: history.at(-1),
    },
    history.length,
  )

  const { data: selectedAction } = useRecurringAction(
    selectedId ?? undefined,
  )

  // Mutations
  const createMutation = useCreateRecurring()
  const deleteMutation = useDeleteRecurring()
  const pauseMutation = usePauseRecurring()
  const resumeMutation = useResumeRecurring()

  const handlePauseResume = (action: RecurringActionSummary) => {
    const mutation = action.enabled ? pauseMutation : resumeMutation
    mutation.mutate(
      { id: action.id },
      {
        onSuccess: () => toast('success', action.enabled ? 'Recurring action paused' : 'Recurring action resumed'),
        onError: (e) => toast('error', 'Operation failed', (e as Error).message),
      },
    )
  }

  const handleDelete = () => {
    if (!deleteTarget) return
    deleteMutation.mutate(
      { id: deleteTarget.id },
      {
        onSuccess: () => {
          setHistory([])
          toast('success', 'Recurring action deleted')
          setDeleteTarget(null)
          if (selectedId === deleteTarget.id) setSelectedId(null)
        },
        onError: (e) => toast('error', 'Delete failed', (e as Error).message),
      },
    )
  }

  const columns = [
    col.accessor('description', {
      header: 'Name',
      cell: (info) => (
        <span className={shared.detailValue}>
          {info.getValue() || info.row.original.id.slice(0, 12) + '...'}
        </span>
      ),
    }),
    col.accessor('cron_expr', {
      header: 'Schedule',
      cell: (info) => (
        <div>
          <span className={styles.cronCell}>{info.getValue()}</span>
          <span className={styles.cronDescription}>
            {describeCron(info.getValue())}
            {info.row.original.timezone !== 'UTC' ? ` (${info.row.original.timezone})` : ''}
          </span>
        </div>
      ),
    }),
    col.display({
      id: 'status',
      header: 'Status',
      cell: (info) => {
        const row = info.row.original
        return (
          <Badge variant={statusVariant(row.enabled, row.next_execution_at)}>
            {statusLabel(row.enabled, row.next_execution_at)}
          </Badge>
        )
      },
    }),
    col.accessor('next_execution_at', {
      header: 'Next Execution',
      cell: (info) => {
        const val = info.getValue()
        return val
          ? <span className={styles.timestampCell} title={val}>{relativeTime(val)}</span>
          : <span className={styles.timestampCell}>-</span>
      },
    }),
    col.accessor('execution_count', {
      header: 'Executions',
      cell: (info) => <span className={styles.countCell}>{info.getValue().toLocaleString()}</span>,
    }),
    col.accessor('provider', {
      header: 'Provider',
      cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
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
              icon={row.enabled ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
              onClick={() => handlePauseResume(row)}
              aria-label={row.enabled ? 'Pause' : 'Resume'}
            >
              {row.enabled ? 'Pause' : 'Resume'}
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
        title="Recurring Actions"
        subtitle="Cron-scheduled actions that fire on a recurring basis"
        actions={
          <Button
            icon={<Plus className="h-3.5 w-3.5" />}
            onClick={() => setShowCreate(true)}
          >
            Create
          </Button>
        }
      />

      <div className={shared.filterBar}>
        <Select
          options={[
            { value: '', label: 'All Statuses' },
            { value: 'active', label: 'Active' },
            { value: 'paused', label: 'Paused' },
          ]}
          value={statusFilter}
          onChange={(e) => {
            setStatusFilter(e.target.value)
            setHistory([])
          }}
        />
      </div>

      <CursorPagination
        label="Recurring actions"
        history={history}
        setHistory={setHistory}
        page={data}
        error={error}
        fetching={isFetching}
        restart={() => {
          setHistory([])
          void refetch()
        }}
      />

      {!error && (
        <DataTable
          data={data?.recurring_actions ?? []}
          columns={columns}
          loading={isLoading}
          onRowClick={(row) => {
            setSelectedId(row.id)
            setDetailTab('overview')
          }}
          emptyTitle="No recurring actions"
          emptyDescription="Create a recurring action to schedule cron-based dispatches."
        />
      )}

      {/* Create modal */}
      <CreateRecurringModal
        open={showCreate}
        onClose={() => setShowCreate(false)}
        onSubmit={(req) => {
          createMutation.mutate(req, {
            onSuccess: (res) => {
              setHistory([])
              toast('success', 'Recurring action created', `ID: ${res.id}`)
              setShowCreate(false)
            },
            onError: (e) => toast('error', 'Create failed', (e as Error).message),
          })
        }}
        loading={createMutation.isPending}
      />

      {/* Detail drawer */}
      <Drawer
        open={!!selectedId}
        onClose={() => setSelectedId(null)}
        title={selectedAction?.description || `Recurring ${selectedId?.slice(0, 12) ?? ''}`}
        wide
      >
        {selectedAction && (
          <RecurringDetailView
            action={selectedAction}
            tab={detailTab}
            onTabChange={setDetailTab}
            onPauseResume={() => handlePauseResume(selectedAction)}
            onDelete={() => {
              setDeleteTarget(selectedAction)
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
        title="Delete Recurring Action"
        name={deleteTarget?.description || deleteTarget?.id.slice(0, 12) || ''}
        warning="This will stop all future executions and cannot be undone."
      />
    </div>
  )
}
