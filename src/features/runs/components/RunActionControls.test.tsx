import assert from 'node:assert/strict'
import { after, afterEach, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'

import { pipelineFixture } from '../../../testing/fixtures'
import { runPresentationFixture } from '../../../testing/presentation'
import type { PipelineRun } from '../../../types/pipelines'
import { pluginFixture } from '../../providers/components/AddProviderModal/pluginFixture'

GlobalRegistrator.register({ width: 1400, height: 900 })

const calls: string[] = []
const blockedWatch = {
  supported: true,
  available: false,
  reason: 'Unlock Pipedash before watching a build',
  watch: null,
}

Object.assign(window, {
  __TAURI_OS_PLUGIN_INTERNALS__: { platform: 'linux' },
  __TAURI_INTERNALS__: {
    invoke: async (command: string) => {
      calls.push(command)

      if (command === 'get_plugins') {
        return []
      }

      return command.includes('watch') && command.includes('status') ? blockedWatch : null
    },
  },
})

const { act, cleanup, fireEvent, render, within } = await import('@testing-library/react')
const { MantineProvider } = await import('@mantine/core')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { queryKeys } = await import('../../../lib/queryKeys')
const { RunActionsProvider } = await import('./RunActionsContext')
const { RunActionButtons } = await import('./RunActionControls')
const { theme } = await import('../../../theme/theme')

const run: PipelineRun = {
  id: 'r1',
  pipeline_id: 'p1',
  run_number: 7,
  status: 'running',
  started_at: '2026-10-25T00:00:00Z',
  concluded_at: null,
  duration_seconds: null,
  logs_url: '',
  commit_sha: null,
  commit_message: null,
  branch: 'main',
  actor: null,
  ...runPresentationFixture(),
}

afterEach(() => cleanup())
after(() => GlobalRegistrator.unregister())

test('an unavailable watch stays focusable with its reason and does not start', async () => {
  const pipeline = pipelineFixture({ id: 'p1', provider_type: 'stub' })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Number.POSITIVE_INFINITY } } })
  client.setQueryData(queryKeys.plugins.list(), [pluginFixture({ provider_type: 'stub' })])
  client.setQueryData(queryKeys.buildWatch.status(), blockedWatch)
  render(
    <MantineProvider theme={theme} env="test">
      <QueryClientProvider client={client}>
        <RunActionsProvider pipeline={pipeline}>
          <RunActionButtons run={run} withDetails={false} />
        </RunActionsProvider>
      </QueryClientProvider>
    </MantineProvider>
  )

  const watch = await within(document.body).findByRole('button', {
    name: 'Watch unavailable: Unlock Pipedash before watching a build',
  })
  assert.equal(watch.hasAttribute('disabled'), false)
  assert.equal(watch.getAttribute('aria-disabled'), 'true')
  assert.equal(watch.hasAttribute('data-disabled'), true)

  act(() => watch.focus())
  const tooltip = await within(document.body).findByRole('tooltip')
  assert.equal(tooltip.textContent, 'Watch unavailable: Unlock Pipedash before watching a build')

  calls.length = 0
  fireEvent.click(watch)
  assert.deepEqual(
    calls.filter((command) => command.includes('watch')),
    []
  )
})
