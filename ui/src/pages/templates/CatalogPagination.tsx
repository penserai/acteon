import type { Dispatch, SetStateAction } from 'react'
import { Button } from '../../components/ui/Button'
import shared from '../../styles/shared.module.css'

interface Props {
  label: string
  history: string[]
  setHistory: Dispatch<SetStateAction<string[]>>
  page?: { count: number; next_cursor?: string | null }
  error: Error | null
  fetching: boolean
  restart: () => void
}

export function CatalogPagination({ label, history, setHistory, page, error, fetching, restart }: Props) {
  return (
    <div aria-label={`${label} pagination`}>
      {error ? <p role="alert">Unable to load {label.toLowerCase()}: {error.message}</p> : (
        <>
          <p>{label} on this page: {page?.count ?? 0}</p>
          {page?.count === 0 && page.next_cursor && <p role="status">No {label.toLowerCase()} on this page. Continue to the next page.</p>}
        </>
      )}
      <div className={shared.actionsCell}>
        <Button variant="secondary" disabled={fetching || history.length === 0} onClick={() => setHistory(previous => previous.slice(0, -1))}>Previous page</Button>
        <Button variant="secondary" disabled={fetching || !!error || !page?.next_cursor} onClick={() => setHistory(previous => [...previous, page!.next_cursor!])}>Next page</Button>
        <Button variant="secondary" disabled={fetching} onClick={restart}>Restart list</Button>
      </div>
    </div>
  )
}
