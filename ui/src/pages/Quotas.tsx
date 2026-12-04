import { useState } from 'react'
import { useIdentity } from '../api/hooks/useIdentity'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import {
  Plus, Pencil, Trash2, Gauge,
} from 'lucide-react'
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
import { Select } from '../components/ui/Select'
import { Modal } from '../components/ui/Modal'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { Drawer } from '../components/ui/Drawer'
import { Tabs } from '../components/ui/Tabs'
import { useToast } from '../components/ui/useToast'
import { relativeTime, capitalize, parseLabels, labelsToText } from '../lib/format'
import type {
  QuotaPolicy,
  QuotaUsage,
  QuotaWindow,
  OverageBehavior,
  CreateQuotaRequest,
  UpdateQuotaRequest,
} from '../types'
import shared from '../styles/shared.module.css'
import styles from './Quotas.module.css'

// ---- Helpers ----

type WindowChoice = Exclude<QuotaWindow, object> | 'custom'
type BehaviorChoice = 'block' | 'warn' | 'degrade' | 'notify'

const WINDOW_OPTIONS: { value: WindowChoice; label: string }[] = [
  { value: 'hourly', label: 'Hourly' },
  { value: 'daily', label: 'Daily' },
  { value: 'weekly', label: 'Weekly' },
  { value: 'monthly', label: 'Monthly' },
  { value: 'custom', label: 'Custom seconds' },
]

const BEHAVIOR_OPTIONS: { value: BehaviorChoice; label: string }[] = [
  { value: 'block', label: 'Block' },
  { value: 'warn', label: 'Warn' },
  { value: 'degrade', label: 'Degrade' },
  { value: 'notify', label: 'Notify' },
]

function windowLabel(window: QuotaWindow | undefined): string {
  if (!window) return ''
  return typeof window === 'string' ? capitalize(window) : `${window.custom.seconds}s`
}

function behaviorChoice(behavior: OverageBehavior): BehaviorChoice {
  return typeof behavior === 'string' ? behavior : 'degrade' in behavior ? 'degrade' : 'notify'
}

function behaviorLabel(behavior: OverageBehavior): string {
  if (typeof behavior === 'string') return capitalize(behavior)
  return 'degrade' in behavior
    ? `Degrade: ${behavior.degrade.fallback_provider}`
    : `Notify: ${behavior.notify.target}`
}

function behaviorVariant(behavior: OverageBehavior): 'error' | 'warning' | 'info' | 'neutral' {
  switch (behaviorChoice(behavior)) {
    case 'block': return 'error'
    case 'warn': return 'warning'
    case 'degrade': return 'info'
    case 'notify': return 'neutral'
  }
}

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

// ---- Create/Edit Form Modal ----

function QuotaFormModal({ open, onClose, onSubmit, loading, title, initial }: {
  open: boolean
  onClose: () => void
  onSubmit: (req: CreateQuotaRequest) => void
  loading: boolean
  title: string
  initial?: QuotaPolicy
}) {
  const [formPrincipal, setFormPrincipal] = useState(initial?.principal ?? '')
  const [perPrincipal, setPerPrincipal] = useState(initial?.per_principal ?? false)
  const [maxActions, setMaxActions] = useState(initial?.max_actions?.toString() ?? '1000')
  const [window, setWindow] = useState<WindowChoice>(
    typeof initial?.window === 'object' ? 'custom' : initial?.window ?? 'daily',
  )
  const [customSeconds, setCustomSeconds] = useState(
    typeof initial?.window === 'object' ? String(initial.window.custom.seconds) : '3600',
  )
  const [behavior, setBehavior] = useState<BehaviorChoice>(behaviorChoice(initial?.overage_behavior ?? 'block'))
  const initialBehavior = initial?.overage_behavior
  const [behaviorTarget, setBehaviorTarget] = useState(
    typeof initialBehavior === 'object'
      ? 'degrade' in initialBehavior ? initialBehavior.degrade.fallback_provider : initialBehavior.notify.target
      : '',
  )
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  const [description, setDescription] = useState(initial?.description ?? '')
  const [labelsText, setLabelsText] = useState(
    initial?.labels ? labelsToText(initial.labels) : '',
  )

  const handleSubmit = () => {
    const labels = parseLabels(labelsText)
    onSubmit({
      principal: formPrincipal.trim() ? formPrincipal.trim() : undefined,
      per_principal: perPrincipal,
      max_actions: parseInt(maxActions, 10) || 0,
      window: window === 'custom' ? customSeconds : window,
      overage_behavior: behavior === 'degrade'
        ? { degrade: { fallback_provider: behaviorTarget.trim() } }
        : behavior === 'notify' ? { notify: { target: behaviorTarget.trim() } } : behavior,
      enabled,
      description,
      labels,
    })
  }

  const isEdit = !!initial
  const isValid = Number.isSafeInteger(Number(maxActions)) && Number(maxActions) > 0
    && (window !== 'custom' || (Number.isSafeInteger(Number(customSeconds)) && Number(customSeconds) > 0))
    && ((behavior !== 'degrade' && behavior !== 'notify') || !!behaviorTarget.trim())

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={title}
      size="lg"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>Cancel</Button>
          <Button
            loading={loading}
            onClick={handleSubmit}
            disabled={!isValid}
            icon={<Gauge className="h-3.5 w-3.5" />}
          >
            {isEdit ? 'Update' : 'Create'}
          </Button>
        </>
      }
    >
      <div className={shared.formSection}>

        <div className={shared.formGrid}>
          <Input
            label="Principal (caller id, optional)"
            value={formPrincipal}
            onChange={(e) => setFormPrincipal(e.target.value)}
            placeholder="leave blank to apply to all callers"
            disabled={isEdit || perPrincipal}
          />
          <Select
            label="Per-Principal Counter"
            options={[
              { value: 'false', label: 'Shared (one counter for the scope)' },
              { value: 'true', label: 'Per caller (separate counter per user)' },
            ]}
            value={perPrincipal ? 'true' : 'false'}
            onChange={(e) => setPerPrincipal(e.target.value === 'true')}
            disabled={!!formPrincipal.trim()}
          />
        </div>

        <div className={shared.formGrid}>
          <Input
            label="Max Actions *"
            type="number"
            value={maxActions}
            onChange={(e) => setMaxActions(e.target.value)}
            placeholder="1000"
            min="1"
          />
          <Select
            label="Window *"
            options={WINDOW_OPTIONS}
            value={window}
            onChange={(e) => setWindow(e.target.value as WindowChoice)}
          />
        </div>

        {window === 'custom' && (
          <Input label="Window seconds *" type="number" min="1" value={customSeconds}
            onChange={(e) => setCustomSeconds(e.target.value)} />
        )}

        <div className={shared.formGrid}>
          <Select
            label="Overage Behavior *"
            options={BEHAVIOR_OPTIONS}
            value={behavior}
            onChange={(e) => setBehavior(e.target.value as BehaviorChoice)}
          />
          <Select
            label="Status"
            options={[
              { value: 'true', label: 'Enabled' },
              { value: 'false', label: 'Disabled' },
            ]}
            value={enabled ? 'true' : 'false'}
            onChange={(e) => setEnabled(e.target.value === 'true')}
          />
        </div>

        {(behavior === 'degrade' || behavior === 'notify') && (
          <Input label={behavior === 'degrade' ? 'Fallback provider *' : 'Notification target *'}
            value={behaviorTarget} onChange={(e) => setBehaviorTarget(e.target.value)} />
        )}

        <Input
          label="Description"
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="Daily action limit for production"
        />

        <div>
          <label className={shared.textareaLabel} htmlFor="quota-labels">Labels (key=value, one per line)</label>
          <textarea
            id="quota-labels"
            value={labelsText}
            onChange={(e) => setLabelsText(e.target.value)}
            className={styles.textarea}
            placeholder={"team=platform\ntier=enterprise"}
          />
        </div>
      </div>
    </Modal>
  )
}

// ---- Detail View ----

function QuotaDetailView({ quota, usage, tab, onTabChange, onEdit, onDelete }: {
  quota: QuotaPolicy
  usage: QuotaUsage | null
  tab: string
  onTabChange: (t: string) => void
  onEdit: () => void
  onDelete: () => void
}) {
  const usedPct = usage && usage.limit > 0
    ? Math.min((usage.used / usage.limit) * 100, 100)
    : 0
  const pctColorClass = usedPct > 90
    ? styles.progressRed
    : usedPct > 75
      ? styles.progressYellow
      : styles.progressGreen

  return (
    <div>
      <div className={styles.tabContainer}>
        <Tabs
          tabs={[
            { id: 'overview', label: 'Overview' },
            { id: 'usage', label: 'Usage' },
          ]}
          active={tab}
          onChange={onTabChange}
          size="sm"
        />
      </div>

      {tab === 'overview' && (
        <div className={styles.detailContent}>
          {Object.entries({
            'ID': quota.id,
            'Namespace': quota.namespace,
            'Tenant': quota.tenant,
            'Principal': quota.principal ?? (quota.per_principal ? '* (per caller)' : '* (any caller)'),
            'Max Actions': quota.max_actions.toLocaleString(),
            'Window': windowLabel(quota.window),
            'Overage Behavior': behaviorLabel(quota.overage_behavior),
            'Status': quota.enabled ? 'Enabled' : 'Disabled',
            'Description': quota.description ?? '-',
            'Created': relativeTime(quota.created_at),
            'Updated': relativeTime(quota.updated_at),
          }).map(([k, v]) => (
            <div key={k} className={shared.detailRow}>
              <span className={shared.detailLabel}>{k}</span>
              <span className={styles.detailValueWrap}>{v}</span>
            </div>
          ))}

          {quota.labels && Object.keys(quota.labels).length > 0 && (
            <div>
              <h3 className={styles.sectionTitle}>Labels</h3>
              {Object.entries(quota.labels).map(([k, v]) => (
                <div key={k} className={shared.detailRow}>
                  <span className={shared.detailLabel}>{k}</span>
                  <span className={shared.detailValue}>{v}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'usage' && (
        <div>
          {usage ? (
            <div className={styles.usageSection}>
              <h3 className={styles.usageSectionTitle}>
                Current {windowLabel(usage.window)} Usage
              </h3>
              <div className={styles.usageBarLarge}>
                <div
                  className={`${styles.usageBarFill} ${pctColorClass}`}
                  style={{ width: `${usedPct}%` }}
                />
              </div>
              <div className={styles.usageStats}>
                <span>{usage.used.toLocaleString()} used</span>
                <span>{usage.remaining.toLocaleString()} remaining</span>
                <span>{usage.limit.toLocaleString()} limit</span>
              </div>
              <div className={`${styles.detailContent} ${styles.usageDetailSpacing}`}>
                <div className={shared.detailRow}>
                  <span className={shared.detailLabel}>Resets At</span>
                  <span className={styles.detailValueWrap}>{relativeTime(usage.resets_at)}</span>
                </div>
                <div className={shared.detailRow}>
                  <span className={shared.detailLabel}>Utilization</span>
                  <span className={styles.detailValueWrap}>{usedPct.toFixed(1)}%</span>
                </div>
              </div>
            </div>
          ) : (
            <p className={shared.detailLabel}>No usage data available.</p>
          )}
        </div>
      )}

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
