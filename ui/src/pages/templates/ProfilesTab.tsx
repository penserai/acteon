import { useState } from 'react'
import { createDataTableColumnHelper } from '../../components/ui/tableFeatures'
import { Plus, Pencil, Trash2 } from 'lucide-react'
import {
  useTemplateProfiles,
  useTemplateProfile,
  useCreateProfile,
  useUpdateProfile,
  useDeleteProfile,
} from '../../api/hooks/useTemplates'
import { CursorPagination } from '../../components/ui/CursorPagination'
import { DataTable } from '../../components/ui/DataTable'
import { Button } from '../../components/ui/Button'
import { DeleteConfirmModal } from '../../components/ui/DeleteConfirmModal'
import { Drawer } from '../../components/ui/Drawer'
import { useToast } from '../../components/ui/useToast'
import { relativeTime } from '../../lib/format'
import type { TemplateProfile, UpdateProfileRequest } from '../../types'
import { ProfileFormModal } from './ProfileFormModal'
import { ProfileDetailView } from './ProfileDetailView'
import shared from '../../styles/shared.module.css'
import styles from '../Templates.module.css'

const profileCol = createDataTableColumnHelper<TemplateProfile>()

export function ProfilesTab() {
  const { toast } = useToast()

  const [showCreate, setShowCreate] = useState(false)
  const [editTarget, setEditTarget] = useState<TemplateProfile | null>(null)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<TemplateProfile | null>(null)

  const [history, setHistory] = useState<string[]>([])
  const { data, isLoading, isFetching, error, refetch } = useTemplateProfiles(history.at(-1), history.length)

  const { data: selectedProfile } = useTemplateProfile(selectedId ?? undefined)

  const createMutation = useCreateProfile()
  const updateMutation = useUpdateProfile()
  const deleteMutation = useDeleteProfile()

  const handleDelete = () => {
    if (!deleteTarget) return
    deleteMutation.mutate(deleteTarget.id, {
      onSuccess: () => {
        setHistory([])
        toast('success', 'Profile deleted')
        setDeleteTarget(null)
        if (selectedId === deleteTarget.id) setSelectedId(null)
      },
      onError: (e) => toast('error', 'Delete failed', (e as Error).message),
    })
  }

  const columns = [
    profileCol.accessor('name', {
      header: 'Name',
      cell: (info) => <span className={styles.nameCell}>{info.getValue()}</span>,
    }),
    profileCol.accessor('namespace', {
      header: 'Namespace',
      cell: (info) => <span className={styles.monoCell}>{info.getValue()}</span>,
    }),
    profileCol.accessor('tenant', {
      header: 'Tenant',
      cell: (info) => <span className={styles.monoCell}>{info.getValue()}</span>,
    }),
    profileCol.accessor('fields', {
      header: 'Fields',
      cell: (info) => (
        <span className={styles.monoCell}>
          {Object.keys(info.getValue()).length}
        </span>
      ),
    }),
    profileCol.accessor('description', {
      header: 'Description',
      cell: (info) => (
        <span className={styles.descCell}>{info.getValue() ?? '-'}</span>
      ),
    }),
    profileCol.accessor('updated_at', {
      header: 'Updated',
      cell: (info) => relativeTime(info.getValue()),
    }),
    profileCol.display({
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
              aria-label="Edit profile"
            >
              Edit
            </Button>
            <Button
              variant="ghost"
              size="sm"
              icon={<Trash2 className="h-3.5 w-3.5" />}
              onClick={() => setDeleteTarget(row)}
              aria-label="Delete profile"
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
      <div className={shared.filterBar}>
        <Button
          icon={<Plus className="h-3.5 w-3.5" />}
          onClick={() => setShowCreate(true)}
        >
          Create Profile
        </Button>
      </div>

      <CursorPagination label="Profiles" history={history} setHistory={setHistory} page={data} error={error} fetching={isFetching} restart={() => { setHistory([]); void refetch() }} />
      {!error && (
        <DataTable
          data={data?.profiles ?? []}
          columns={columns}
          loading={isLoading}
          onRowClick={(row) => setSelectedId(row.id)}
          emptyTitle="No profiles on this page"
          emptyDescription="Create a template profile to compose named fields from templates."
        />
      )}

      {/* Create modal */}
      <ProfileFormModal
        key="create"
        open={showCreate}
        onClose={() => setShowCreate(false)}
        onSubmit={(req) => {
          createMutation.mutate(req, {
            onSuccess: (res) => {
              setHistory([])
              toast('success', 'Profile created', `ID: ${res.id}`)
              setShowCreate(false)
            },
            onError: (e) => toast('error', 'Create failed', (e as Error).message),
          })
        }}
        loading={createMutation.isPending}
        title="Create Profile"
      />

      {/* Edit modal */}
      {editTarget && (
        <ProfileFormModal
          key={editTarget.id}
          open={!!editTarget}
          onClose={() => setEditTarget(null)}
          onSubmit={(req) => {
            const body: UpdateProfileRequest = {
              fields: req.fields,
              description: req.description,
              labels: req.labels,
            }
            updateMutation.mutate({ id: editTarget.id, body }, {
              onSuccess: () => {
                setHistory([])
                toast('success', 'Profile updated')
                setEditTarget(null)
              },
              onError: (e) => toast('error', 'Update failed', (e as Error).message),
            })
          }}
          loading={updateMutation.isPending}
          title="Edit Profile"
          initial={editTarget}
        />
      )}

      {/* Detail drawer */}
      <Drawer
        open={!!selectedId}
        onClose={() => setSelectedId(null)}
        title={selectedProfile?.name ?? selectedId ?? ''}
        wide
      >
        {selectedProfile && (
          <ProfileDetailView
            profile={selectedProfile}
            onEdit={() => {
              setEditTarget(selectedProfile)
              setSelectedId(null)
            }}
            onDelete={() => setDeleteTarget(selectedProfile)}
          />
        )}
      </Drawer>

      {/* Delete confirmation modal */}
      <DeleteConfirmModal
        open={!!deleteTarget}
        onClose={() => setDeleteTarget(null)}
        onConfirm={handleDelete}
        loading={deleteMutation.isPending}
        title="Delete Profile"
        name={deleteTarget?.name ?? ''}
      />
    </div>
  )
}
