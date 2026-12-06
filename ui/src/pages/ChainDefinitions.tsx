import { useState } from 'react'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { Plus, Trash2 } from 'lucide-react'
import {
  useChainDefinitions,
  useChainDefinition,
  useSaveChainDefinition,
  useDeleteChainDefinition,
} from '../api/hooks/useChainDefinitions'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { Drawer } from '../components/ui/Drawer'
import { useToast } from '../components/ui/useToast'
import type { ChainDefinitionSummary, ChainDefinition } from '../types'
import { DefinitionDetailView } from './chains/DefinitionDetailView'
import { ChainDefinitionModal } from './chains/ChainDefinitionModal'
import shared from '../styles/shared.module.css'
import styles from './ChainDefinitions.module.css'

const col = createDataTableColumnHelper<ChainDefinitionSummary>()

// ---- Main Component ----

export function ChainDefinitions() {
  const { toast } = useToast()

  const [showCreate, setShowCreate] = useState(false)
  const [editTarget, setEditTarget] = useState<ChainDefinition | null>(null)
  const [selectedName, setSelectedName] = useState<string | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null)
  const [drawerTab, setDrawerTab] = useState('overview')

  const { data, isLoading } = useChainDefinitions()
  const { data: selectedDef } = useChainDefinition(selectedName ?? undefined)
  const saveMutation = useSaveChainDefinition()
  const deleteMutation = useDeleteChainDefinition()

  const handleDelete = () => {
    if (!deleteTarget) return
    deleteMutation.mutate(deleteTarget, {
      onSuccess: () => {
        toast('success', 'Definition deleted')
        setDeleteTarget(null)
        if (selectedName === deleteTarget) setSelectedName(null)
      },
      onError: (e) => toast('error', 'Delete failed', (e as Error).message),
    })
  }

  const handleSave = (def: ChainDefinition) => {
    saveMutation.mutate(def, {
      onSuccess: () => {
        toast('success', editTarget ? 'Definition updated' : 'Definition created')
        setShowCreate(false)
        setEditTarget(null)
      },
      onError: (e) => toast('error', 'Save failed', (e as Error).message),
    })
  }

  const columns = [
    col.accessor('name', {
      header: 'Name',
      cell: (info) => <span className={styles.nameCell}>{info.getValue()}</span>,
    }),
    col.accessor('steps_count', {
      header: 'Steps',
      cell: (info) => <span className={shared.detailValue}>{info.getValue()}</span>,
    }),
    col.display({
      id: 'features',
      header: 'Features',
      cell: (info) => {
        const row = info.row.original
        return (
          <div className={styles.featureBadges}>
            {row.has_branches && <Badge variant="info">Branches</Badge>}
            {row.has_parallel && <Badge variant="warning">Parallel</Badge>}
            {row.has_sub_chains && <Badge variant="neutral">Sub-Chains</Badge>}
          </div>
        )
      },
    }),
    col.accessor('on_failure', {
      header: 'Failure Policy',
      cell: (info) => <Badge variant="neutral">{info.getValue()}</Badge>,
    }),
    col.accessor('timeout_seconds', {
      header: 'Timeout',
      cell: (info) => {
        const val = info.getValue()
        return val ? <span className={shared.detailValue}>{val}s</span> : <span className={shared.detailValue}>-</span>
      },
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
              icon={<Trash2 className="h-3.5 w-3.5" />}
              onClick={() => setDeleteTarget(row.name)}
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
        title="Chain Definitions"
        subtitle="Manage reusable chain workflow definitions"
        actions={
          <div className={styles.headerActions}>
            <Button
              icon={<Plus className="h-3.5 w-3.5" />}
              onClick={() => setShowCreate(true)}
            >
              Create Definition
            </Button>
          </div>
        }
      />

      <DataTable
        data={data?.definitions ?? []}
        columns={columns}
        loading={isLoading}
        onRowClick={(row) => {
          setSelectedName(row.name)
          setDrawerTab('overview')
        }}
        emptyTitle="No chain definitions"
        emptyDescription="Create a chain definition to build reusable multi-step workflows."
      />

      {/* Create modal */}
      <ChainDefinitionModal
        open={showCreate}
        onClose={() => setShowCreate(false)}
        onSave={handleSave}
        loading={saveMutation.isPending}
        initial={null}
      />

      {/* Edit modal */}
      {editTarget && (
        <ChainDefinitionModal
          open={!!editTarget}
          onClose={() => setEditTarget(null)}
          onSave={handleSave}
          loading={saveMutation.isPending}
          initial={editTarget}
        />
      )}

      {/* Detail drawer */}
      <Drawer
        open={!!selectedName}
        onClose={() => setSelectedName(null)}
        title={selectedName ?? ''}
        wide
      >
        {selectedName && (
          <DefinitionDetailView
            name={selectedName}
            definition={selectedDef ?? null}
            tab={drawerTab}
            onTabChange={setDrawerTab}
            onEdit={() => { if (selectedDef) setEditTarget(selectedDef) }}
            onDelete={() => setDeleteTarget(selectedName)}
          />
        )}
      </Drawer>

      {/* Delete confirmation */}
      <DeleteConfirmModal
        open={!!deleteTarget}
        onClose={() => setDeleteTarget(null)}
        onConfirm={handleDelete}
        loading={deleteMutation.isPending}
        title="Delete Chain Definition"
        name={deleteTarget ?? ''}
        warning="This will permanently remove the chain definition. Running chains using this definition will not be affected."
      />
    </div>
  )
}

