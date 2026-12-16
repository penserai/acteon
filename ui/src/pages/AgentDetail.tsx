// /agents/{agentId}
//
// Agent control plane detail view. Three tabs:
//
//   Overview — identity, capabilities, heartbeat status, admin
//              metadata, plus inline lifecycle actions
//              (Suspend / Reinstate / Ban) wired to the
//              admin-state endpoint.
//   Card     — A2A AgentCard view / edit / delete. Empty state has
//              a Create CTA that primes a minimal valid card.
//   Activity — placeholder pointing at the audit trail for now,
//              with a per-agent prefilter when those filters land.

import { useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { ArrowLeft, Ban, RotateCcw, ShieldOff, Trash2 } from 'lucide-react'

import {
  useBusAgent,
  useDeleteBusAgent,
  useSetBusAgentAdminState,
} from '../api/hooks/useBus'
import { AgentServicePanel } from './AgentServicePanel'
import { PageHeader } from '../components/layout/PageHeader'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { DeleteConfirmModal } from '../components/ui/DeleteConfirmModal'
import { EmptyState } from '../components/ui/EmptyState'
import { Tabs } from '../components/ui/Tabs'
import { Skeleton } from '../components/ui/Skeleton'
import { useToast } from '../components/ui/useToast'
import { adminVariant, statusVariant } from './agents/agentVariants'
import { OverviewPanel, ActivityPanel } from './agents/AgentOverviewPanel'
import { CardPanel } from './agents/AgentCardPanel'
import { AdminStateModal } from './agents/AdminStateModal'
import styles from './Agents.module.css'

export function AgentDetail() {
  const { agentId } = useParams<{ agentId: string }>()
  const navigate = useNavigate()
  const { toast } = useToast()

  const { data: agent, isLoading } = useBusAgent(agentId)
  const setAdmin = useSetBusAgentAdminState()
  const del = useDeleteBusAgent()

  const [deleteOpen, setDeleteOpen] = useState(false)
  const [adminModal, setAdminModal] = useState<'suspend' | 'ban' | null>(null)
  const [activeTab, setActiveTab] = useState<'overview' | 'card' | 'activity' | 'tasks'>('overview')

  function reinstate() {
    if (!agentId) return
    setAdmin.mutate(
      { agentId, body: { admin_state: 'active' } },
      {
        onSuccess: () => toast('success', `Reinstated ${agentId}`),
        onError: (e) => toast('error', 'Reinstate failed', (e as Error).message),
      },
    )
  }

  function doDelete() {
    if (!agentId) return
    del.mutate(
      { agentId },
      {
        onSuccess: () => {
          toast('success', `Deleted ${agentId}`)
          navigate('/agents')
        },
        onError: (e) => toast('error', 'Delete failed', (e as Error).message),
      },
    )
  }

  if (isLoading) {
    return (
      <div>
        <PageHeader title="Agent" />
        <Skeleton className="h-40 w-full" />
      </div>
    )
  }

  if (!agent) {
    return (
      <div>
        <PageHeader title="Agent" />
        <EmptyState title="Agent not found" description="The agent record may have been deleted, or you may not have access to it." />
      </div>
    )
  }

  const adminEffective = (agent.admin_state ?? 'active') as 'active' | 'suspended' | 'banned'
  const isActive = adminEffective === 'active'

  return (
    <div>
      <PageHeader
        title={agent.agent_id}
        subtitle={`${agent.namespace} / ${agent.tenant}`}
        actions={
          <div className={styles.headerActions}>
            <Link to="/agents" className={styles.muted}>
              <ArrowLeft className="h-4 w-4 inline" /> All agents
            </Link>
            <Badge variant={adminVariant(adminEffective)}>{adminEffective}</Badge>
            <Badge variant={statusVariant(agent.status)} size="sm">{agent.status}</Badge>
            {isActive && (
              <>
                <Button
                  variant="secondary"
                  size="sm"
                  icon={<ShieldOff className="h-3.5 w-3.5" />}
                  onClick={() => setAdminModal('suspend')}
                >
                  Suspend
                </Button>
                <Button
                  variant="danger"
                  size="sm"
                  icon={<Ban className="h-3.5 w-3.5" />}
                  onClick={() => setAdminModal('ban')}
                >
                  Ban
                </Button>
              </>
            )}
            {!isActive && (
              <Button
                variant="primary"
                size="sm"
                icon={<RotateCcw className="h-3.5 w-3.5" />}
                onClick={reinstate}
                loading={setAdmin.isPending}
              >
                Reinstate
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              icon={<Trash2 className="h-3.5 w-3.5" />}
              onClick={() => setDeleteOpen(true)}
            >
              Delete
            </Button>
          </div>
        }
      />

      <Tabs
        tabs={[
          { id: 'overview', label: 'Overview' },
          { id: 'card', label: 'A2A Card' },
          { id: 'activity', label: 'Activity' },
          { id: 'tasks', label: 'Governed tasks' },
        ]}
        active={activeTab}
        onChange={(id) => setActiveTab(id as 'overview' | 'card' | 'activity' | 'tasks')}
      />
      {activeTab === 'overview' && <OverviewPanel agent={agent} />}
      {activeTab === 'card' && (
        <CardPanel
          namespace={agent.namespace}
          tenant={agent.tenant}
          agentId={agent.agent_id}
          agentName={agent.display_name ?? agent.agent_id}
        />
      )}
      {activeTab === 'activity' && <ActivityPanel agent={agent} />}
      {activeTab === 'tasks' && <AgentServicePanel key={`${agent.namespace}/${agent.tenant}/${agent.agent_id}`} namespace={agent.namespace} tenant={agent.tenant} agent={agent.agent_id} />}

      <AdminStateModal
        open={adminModal !== null}
        mode={adminModal}
        onClose={() => setAdminModal(null)}
        onSubmit={(body) => {
          if (!agentId) return
          setAdmin.mutate(
            { agentId, body },
            {
              onSuccess: () => {
                toast('success', `${body.admin_state} ${agentId}`)
                setAdminModal(null)
              },
              onError: (e) => toast('error', 'Admin state failed', (e as Error).message),
            },
          )
        }}
        loading={setAdmin.isPending}
      />

      <DeleteConfirmModal
        open={deleteOpen}
        onClose={() => setDeleteOpen(false)}
        onConfirm={doDelete}
        loading={del.isPending}
        title="Delete agent"
        name={agent.agent_id}
        warning="Deletes the agent record entirely. The audit metadata on this row will be lost — prefer Ban if you want to keep the audit trail."
      />
    </div>
  )
}
