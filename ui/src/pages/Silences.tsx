import { useMemo, useState } from 'react'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { BellOff, Plus, X } from 'lucide-react'
import { useIdentity } from '../api/hooks/useIdentity'
import {
  useSilences,
  useCreateSilence,
  useExpireSilence,
  useUpdateSilence,
} from '../api/hooks/useSilences'
import { CursorPagination } from '../components/ui/CursorPagination'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { Modal } from '../components/ui/Modal'
import { Drawer } from '../components/ui/Drawer'
import { Toggle } from '../components/ui/Toggle'
import { useToast } from '../components/ui/useToast'
import { formatCountdown, relativeTime } from '../lib/format'
import type { Silence } from '../types'
import { MatchersSummary } from './silences/MatchersSummary'
import { SilenceDetail } from './silences/SilenceDetail'
import { SilenceCreateModal } from './silences/SilenceCreateModal'
import shared from '../styles/shared.module.css'
import styles from './Silences.module.css'

const col = createDataTableColumnHelper<Silence>()

export function Silences() {
  const { data: identity } = useIdentity()
  return <SilencesContent key={JSON.stringify(identity)} />
}

function SilencesContent() {
  const { toast } = useToast()

  const [includeExpired, setIncludeExpired] = useState(false)
  const [history, setHistory] = useState<string[]>([])

  const [showCreate, setShowCreate] = useState(false)
  const [selected, setSelected] = useState<Silence | null>(null)
  const [expireTarget, setExpireTarget] = useState<Silence | null>(null)

  const { data: page, isLoading, isFetching, error, refetch } = useSilences(
    {
      includeExpired,
      cursor: history.at(-1),
    },
    history.length,
  )

  const createMutation = useCreateSilence()
  const updateMutation = useUpdateSilence()
  const expireMutation = useExpireSilence()

  const handleExpire = () => {
    if (!expireTarget) return
    expireMutation.mutate(expireTarget.id, {
      onSuccess: () => {
        setHistory([])
        toast('success', 'Silence expired')
        setExpireTarget(null)
        if (selected?.id === expireTarget.id) setSelected(null)
      },
      onError: (e) => toast('error', 'Expire failed', (e as Error).message),
    })
  }

  const columns = useMemo(
    () => [
      col.accessor('active', {
        header: 'Status',
        cell: (info) => (
          <Badge variant={info.getValue() ? 'success' : 'neutral'} size="sm">
            {info.getValue() ? 'Active' : 'Expired'}
          </Badge>
        ),
      }),
      col.accessor('matchers', {
        header: 'Matchers',
        cell: (info) => <MatchersSummary matchers={info.getValue()} />,
      }),
      col.accessor('tenant', {
        header: 'Tenant',
        cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
      }),
      col.accessor('namespace', {
        header: 'Namespace',
        cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
      }),
      col.accessor('comment', {
        header: 'Comment',
        cell: (info) => <span className={styles.commentCell}>{info.getValue()}</span>,
      }),
      col.accessor('ends_at', {
        header: 'Ends',
        cell: (info) => {
          const row = info.row.original
          return (
            <span className={styles.expiryTime}>
              {row.active ? formatCountdown(info.getValue()) : relativeTime(info.getValue())}
            </span>
          )
        },
      }),
      col.accessor('created_by', {
        header: 'Created by',
        cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
      }),
      col.display({
        id: 'actions',
        header: '',
        cell: (info) => {
          const row = info.row.original
          if (!row.active) return null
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
                icon={<X className="h-3.5 w-3.5" />}
                onClick={() => setExpireTarget(row)}
                aria-label="Expire silence"
              >
                Expire
              </Button>
            </div>
          )
        },
      }),
    ],
    [],
  )

  return (
    <div>
      <PageHeader
        title="Silences"
        subtitle="Time-bounded label matchers that suppress dispatched actions"
        actions={
          <Button
            icon={<Plus className="h-3.5 w-3.5" />}
            onClick={() => setShowCreate(true)}
          >
            Create Silence
          </Button>
        }
      />

      <div className={styles.filterRow}>
        <label className={styles.toggleLabel}>
          <Toggle
            checked={includeExpired}
            onChange={(checked) => {
              setIncludeExpired(checked)
              setHistory([])
            }}
            label="Include expired"
          />
          Include expired
        </label>
      </div>

      <CursorPagination
        label="Silences"
        history={history}
        setHistory={setHistory}
        page={page}
        error={error}
        fetching={isFetching}
        restart={() => {
          setHistory([])
          void refetch()
        }}
      />

      {!error && (
        <DataTable
          data={page?.silences ?? []}
          columns={columns}
          loading={isLoading}
          onRowClick={setSelected}
          emptyTitle="No silences"
          emptyDescription={
            includeExpired
              ? 'No silences match your filters.'
              : 'No active silences. Create one to mute dispatches during a maintenance window or incident.'
          }
        />
      )}

      <SilenceCreateModal
        open={showCreate}
        onClose={() => setShowCreate(false)}
        loading={createMutation.isPending}
        onSubmit={(req) =>
          createMutation.mutate(req, {
            onSuccess: (res) => {
              setHistory([])
              toast('success', 'Silence created', `ID: ${res.id.slice(0, 12)}…`)
              setShowCreate(false)
            },
            onError: (e) => toast('error', 'Create failed', (e as Error).message),
          })
        }
      />

      <Drawer
        open={!!selected}
        onClose={() => setSelected(null)}
        title={selected ? `Silence ${selected.id.slice(0, 12)}…` : ''}
        wide
        footer={
          selected && selected.active ? (
            <Button
              variant="danger"
              size="sm"
              icon={<BellOff className="h-3.5 w-3.5" />}
              onClick={() => setExpireTarget(selected)}
            >
              Expire silence
            </Button>
          ) : undefined
        }
      >
        {selected && (
          <SilenceDetail
            silence={selected}
            onExtend={(minutes) => {
              const currentEnd = new Date(selected.ends_at).getTime()
              const baseTime = selected.active && currentEnd > Date.now() ? currentEnd : Date.now()
              const newEnd = new Date(baseTime + minutes * 60 * 1000).toISOString()
              updateMutation.mutate(
                { id: selected.id, body: { ends_at: newEnd } },
                {
                  onSuccess: (res) => {
                    toast('success', 'Silence extended')
                    setSelected(res)
                  },
                  onError: (e) =>
                    toast('error', 'Extend failed', (e as Error).message),
                },
              )
            }}
            extending={updateMutation.isPending}
          />
        )}
      </Drawer>

      <Modal
        open={!!expireTarget}
        onClose={() => setExpireTarget(null)}
        title="Expire silence"
        size="sm"
        footer={
          <>
            <Button variant="secondary" onClick={() => setExpireTarget(null)}>
              Cancel
            </Button>
            <Button
              variant="danger"
              loading={expireMutation.isPending}
              onClick={handleExpire}
              icon={<BellOff className="h-3.5 w-3.5" />}
            >
              Expire silence
            </Button>
          </>
        }
      >
        <p className={shared.deleteWarning}>
          Expire silence for{' '}
          <span className={shared.deleteName}>
            {expireTarget ? `${expireTarget.tenant}/${expireTarget.namespace}` : ''}
          </span>
          ? Matching dispatches will resume immediately. The audit record stays
          queryable.
        </p>
      </Modal>
    </div>
  )
}
