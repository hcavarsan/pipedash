import assert from 'node:assert/strict'
import { after, afterEach, beforeEach, type TestContext, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'

import { installLogViewerLayout } from '../../../testing/logViewerLayout'
import type {
  LogDocumentMeta,
  LogLinesPage,
  LogSearchQuery,
  LogSearchResult,
  RunLogDocument,
  RunLogNode,
  RunLogSearch,
  RunLogTree,
} from '../../../types/logs'
import type { LogViewerHandle } from '../../logs/lib/logViewerTypes'

GlobalRegistrator.register({ width: 1400, height: 900 })

const { act, cleanup, render, waitFor, within } = await import('@testing-library/react')
const { userEvent } = await import('@testing-library/user-event')
const { MantineProvider } = await import('@mantine/core')
const { environmentManager, notifyManager, QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { MemoryRouter } = await import('react-router-dom')
const { createElement, createRef } = await import('react')
const { wsClient } = await import('../../../services/websocket')
const { apiService } = await import('../../../services/api')
const { tauriService } = await import('../../../services/tauri')
const { RunLogsPanel } = await import('./RunLogsPanel')

const wasServer = environmentManager.isServer()

environmentManager.setIsServer(() => false)
notifyManager.setNotifyFunction((callback) => act(callback))

const view = () => within(document.body)

const job = (id: string, name: string): RunLogNode => ({
  id,
  parent_id: null,
  kind: 'job',
  name,
  status: 'success',
  started_at: null,
  finished_at: null,
  duration_seconds: null,
  log: 'ready',
  web_url: null,
  depth: 0,
  navigable: true,
})

const tree: RunLogTree = {
  nodes: [job('1', 'build'), job('2', 'deploy')],
  default_node_id: '1',
  complete: true,
  groups: [{ stage: null, node_ids: ['1', '2'], failed_first_node_ids: ['1', '2'], skipped_node_ids: [] }],
  step_ids_by_node: {},
}

const meta = (nodeId: string): LogDocumentMeta => ({
  node_id: nodeId,
  revision: 1,
  complete: true,
  truncated: false,
  line_count: 200,
  text_bytes: 2000,
  first_timestamp_ms: null,
  styles: [],
  sections: [],
  error_lines: [],
  warning_lines: [],
  error_total: 0,
  warning_total: 0,
  focus_line: null,
  updated_at_ms: 0,
  stable_lines: 0,
  previous_revision: null,
  refresh_error: null,
})

const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })

let restoreLayout: (() => void) | null = null

beforeEach(() => {
  client.clear()
  restoreLayout = installLogViewerLayout()
})

afterEach(async () => {
  await act(async () => cleanup())
  restoreLayout?.()
  restoreLayout = null
})

after(async () => {
  client.clear()
  notifyManager.setNotifyFunction((callback) => callback())
  environmentManager.setIsServer(() => wasServer)
  await GlobalRegistrator.unregister()
})

function stubService(context: TestContext, options: { focusLine?: number; runJobs?: RunLogSearch['jobs'] } = {}) {
  const open = async (_p: string, _r: number, nodeId: string): Promise<RunLogDocument> => ({
    state: 'ready',
    ...meta(nodeId),
    focus_line: nodeId === '2' ? (options.focusLine ?? null) : null,
  })
  const read = async (
    _p: string,
    _r: number,
    nodeId: string,
    _rev: number,
    start: number,
    count: number
  ): Promise<LogLinesPage> => ({
    start,
    lines: Array.from({ length: count }, (_, index) => ({ text: `${nodeId} line ${start + index}` })),
  })
  const find = async (
    _p: string,
    _r: number,
    nodeId: string,
    _rev: number,
    _s: string,
    query: LogSearchQuery
  ): Promise<LogSearchResult> => {
    const lines = nodeId === '2' && query.text === 'boom' ? [40, 90, 160] : []

    return { matches: lines.map((line) => [line, 0, 4]), total: lines.length, capped: false }
  }
  const runSearches: LogSearchQuery[] = []
  const findInRun = async (_p: string, _r: number, _s: string, query: LogSearchQuery): Promise<RunLogSearch> => {
    runSearches.push(query)

    return {
      jobs: options.runJobs ?? [{ node_id: '2', name: 'deploy', total: 3, capped: false }],
      loading: 0,
      unavailable: 1,
    }
  }

  for (const target of [apiService, tauriService]) {
    context.mock.method(target, 'getRunLogTree', async () => tree)
    context.mock.method(target, 'openRunLog', open)
    context.mock.method(target, 'readRunLogLines', read)
    context.mock.method(target, 'searchRunLog', find)
    context.mock.method(target, 'searchRunLogs', findInRun)
  }
  const listeners: Array<{ name: string; handler: (payload: unknown) => void }> = []
  context.mock.method(wsClient, 'listen', async (name: string, handler: (payload: unknown) => void) => {
    listeners.push({ name, handler })

    return () => undefined
  })
  const emit = (name: string, payload: unknown) => {
    for (const listener of listeners.filter((entry) => entry.name === name)) {
      listener.handler(payload)
    }
  }

  return { runSearches, emit }
}

function mount() {
  return render(
    createElement(
      MemoryRouter,
      null,
      createElement(
        QueryClientProvider,
        { client },
        createElement(
          MantineProvider,
          null,
          createElement(RunLogsPanel, {
            pipelineId: 'stub__1__web',
            pipelineName: 'web',
            runNumber: 7,
            providerName: 'Stub',
            providerType: 'stub',
            narrow: false,
            viewerRef: createRef<LogViewerHandle>(),
          })
        )
      )
    )
  )
}

test('searching all jobs lists the jobs with matches and opens the picked one with the same search', async (context) => {
  const { runSearches, emit } = stubService(context)
  const user = userEvent.setup({ document, delay: null })

  mount()
  await waitFor(() => assert.ok(view().getByText('1 line 0')))

  await user.type(view().getByRole('textbox', { name: 'Search logs' }), 'boom')
  await user.click(view().getByRole('button', { name: 'Search all jobs' }))

  const results = await view().findByRole('navigation', { name: 'Jobs with matches' }, { timeout: 3000 })

  await waitFor(() => assert.ok(within(results).getByText('3 matches')), { timeout: 3000 })
  assert.equal(within(results).queryByText('build'), null)
  assert.ok(within(results).getByText("Couldn't search 1 job"))
  assert.deepEqual(runSearches.at(-1), { text: 'boom', regex: false, case_sensitive: false })

  const searchesBeforeReady = runSearches.length

  act(() => emit('run-log-ready', { pipelineId: 'stub__1__web', runNumber: 7, nodeId: '2', revision: 2 }))
  await waitFor(() => assert.ok(runSearches.length > searchesBeforeReady))

  await user.click(within(results).getByRole('button', { name: /deploy/ }))

  await waitFor(() => assert.equal(view().getByRole('textbox', { name: 'Search logs' }).getAttribute('value'), 'boom'))
  await waitFor(() => assert.ok(view().getAllByText('1 of 3').length > 0), { timeout: 3000 })
  assert.ok(view().getByText('2 line 40'))

  await user.click(view().getByRole('button', { name: 'Search all jobs' }))
  const jobs = await view().findByRole('navigation', { name: 'Jobs' })

  assert.ok(within(jobs).getByText('build'))
})

test('reopening a job with a cached search keeps its first match instead of the focus line', async (context) => {
  stubService(context, {
    focusLine: 190,
    runJobs: [
      { node_id: '1', name: 'build', total: 1, capped: false },
      { node_id: '2', name: 'deploy', total: 3, capped: false },
    ],
  })
  const user = userEvent.setup({ document, delay: null })

  mount()
  await waitFor(() => assert.ok(view().getByText('1 line 0')))

  await user.type(view().getByRole('textbox', { name: 'Search logs' }), 'boom')
  await user.click(view().getByRole('button', { name: 'Search all jobs' }))

  const results = await view().findByRole('navigation', { name: 'Jobs with matches' }, { timeout: 3000 })

  await waitFor(() => assert.ok(within(results).getByText('3 matches')), { timeout: 3000 })
  await user.click(within(results).getByRole('button', { name: /deploy/ }))
  await waitFor(() => assert.ok(view().getByText('2 line 40')), { timeout: 3000 })

  await user.click(within(results).getByRole('button', { name: /build/ }))
  await waitFor(() => assert.ok(view().getByText('1 line 0')))

  await user.click(within(results).getByRole('button', { name: /deploy/ }))
  await waitFor(() => assert.ok(view().getAllByText('1 of 3').length > 0), { timeout: 3000 })
  assert.ok(view().getByText('2 line 40'))
  assert.equal(view().queryByText('2 line 190'), null)
})
