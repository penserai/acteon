// Phase 7 — Agentic Bus admin surface.
//
// Single page with tabs across the bus primitives shipped in
// Phases 1–6c: Topics, Subscriptions (with per-partition lag),
// Agents (heartbeat), Conversations (drilldown link), and
// pre-publish HITL Approvals. The bus is conceptually one feature;
// keeping it on one route avoids fan-out in the sidebar and lets
// operators jump between, say, the conversation thread and the
// matching approval row without losing namespace/tenant filters.

import { useSearchParams } from 'react-router-dom'

import { PageHeader } from '../components/layout/PageHeader'
import { Tabs } from '../components/ui/Tabs'
import { TopicsPanel } from './bus/TopicsPanel'
import { SubscriptionsPanel } from './bus/SubscriptionsPanel'
import { AgentsPanel } from './bus/AgentsPanel'
import { ConversationsPanel } from './bus/ConversationsPanel'
import { ApprovalsPanel } from './bus/ApprovalsPanel'

type TabId = 'topics' | 'subscriptions' | 'agents' | 'conversations' | 'approvals'

const TABS: { id: TabId; label: string }[] = [
  { id: 'topics', label: 'Topics' },
  { id: 'subscriptions', label: 'Subscriptions' },
  { id: 'agents', label: 'Agents' },
  { id: 'conversations', label: 'Conversations' },
  { id: 'approvals', label: 'Approvals' },
]

export function Bus() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = (searchParams.get('tab') as TabId) ?? 'topics'

  const setTab = (id: string) => {
    const next = new URLSearchParams(searchParams)
    next.set('tab', id)
    setSearchParams(next)
  }

  return (
    <div>
      <PageHeader title="Agentic Bus" subtitle="Topics, subscriptions, agents, conversations, and HITL approvals." />

      <Tabs tabs={TABS} active={tab} onChange={setTab} />
      <div className="mt-4">
        {tab === 'topics' && <TopicsPanel />}
        {tab === 'subscriptions' && <SubscriptionsPanel />}
        {tab === 'agents' && <AgentsPanel />}
        {tab === 'conversations' && <ConversationsPanel />}
        {tab === 'approvals' && <ApprovalsPanel />}
      </div>
    </div>
  )
}

