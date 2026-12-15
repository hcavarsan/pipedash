import assert from 'node:assert/strict'
import { after, afterEach, beforeEach, mock, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'

import { pipelineFixture, providerSummaryFixture } from '../../../testing/fixtures'
import type { PreferenceChange } from '../../../types/notification_preferences'
import type { LocalNotificationSettings, NotificationPreferences } from '../../../types/notifications'

GlobalRegistrator.register({ width: 1400, height: 900 })

Object.assign(window, {
  __TAURI_OS_PLUGIN_INTERNALS__: { platform: 'ios' },
  __TAURI_INTERNALS__: { invoke: async () => null },
})

const { cleanup, render, waitFor, within } = await import('@testing-library/react')
const { userEvent } = await import('@testing-library/user-event')
const { MantineProvider } = await import('@mantine/core')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { queryKeys } = await import('../../../lib/queryKeys')
const { mobileService } = await import('../../../services/mobile')
const { service } = await import('../../../services/service')
const { useNotificationStore, DEFAULT_NOTIFICATION_PREFERENCES } = await import('../../../stores/notificationStore')
const { MemoryRouter } = await import('react-router-dom')
const { NotificationsSection } = await import('./NotificationsSection')

const view = () => within(document.body)
const settings: LocalNotificationSettings = {
  enabled: false,
  available: true,
  reason: null,
  alertHost: null,
  pushProblem: null,
}
let reads = 0

function mount() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  client.setQueryData(queryKeys.pipelines.list(), [pipelineFixture({ id: 'stub__1__acme/api__ci.yml' })])
  client.setQueryData(queryKeys.providers.list(), [providerSummaryFixture({ id: 1, name: 'Stub' })])
  render(
    <MantineProvider env="test">
      <QueryClientProvider client={client}>
        <MemoryRouter>
          <NotificationsSection />
        </MemoryRouter>
      </QueryClientProvider>
    </MantineProvider>
  )
}

const isDisabled = (label: string): boolean => {
  const control = view().getByRole('switch', { name: new RegExp(`^${label}`) })

  return control instanceof HTMLInputElement && control.disabled
}

beforeEach(() => {
  reads = 0
  mock.method(mobileService, 'getLocalNotificationSettings', async () => {
    reads += 1

    if (reads === 1) {
      throw new Error('Host unreachable')
    }

    return settings
  })
})

afterEach(() => {
  cleanup()
  useNotificationStore.setState({ preferences: DEFAULT_NOTIFICATION_PREFERENCES })
  mock.restoreAll()
})

after(() => GlobalRegistrator.unregister())

for (const layout of ['desktop', 'mobile']) {
  test(`branch tags restore, add and clear names on ${layout}`, async () => {
    const user = userEvent.setup({ document })
    if (layout === 'mobile') {
      mock.getter(navigator, 'userAgent', () => 'iPhone')
    }
    useNotificationStore.getState().adoptPreferences({ ...DEFAULT_NOTIFICATION_PREFERENCES, branches: ['main'] })
    const changes: PreferenceChange[] = []
    mock.method(
      service,
      'changeNotificationPreference',
      async (change: PreferenceChange, preferences: NotificationPreferences) => {
        changes.push(change)
        assert.equal(change.type, 'branches')
        return { preferences: { ...preferences, branches: change.branches }, pipeline_states: {} }
      }
    )
    mount()
    assert.equal(Boolean(view().queryByRole('heading', { name: 'Notify me about' })), layout === 'mobile')
    assert.ok(view().getByText('main'))
    await user.type(view().getByRole('combobox', { name: 'Branches' }), 'Main{Enter}')
    await view().findByText('Main')
    await user.click(view().getByRole('button', { name: 'Clear branches' }))
    await waitFor(() =>
      assert.deepEqual(changes, [
        { type: 'branches', branches: ['main', 'Main'] },
        { type: 'branches', branches: [] },
      ])
    )
    assert.equal(view().queryByText('main'), null)
    assert.equal(view().queryByText('Main'), null)
  })
}

test('a failed device settings read shows Retry, keeps other preferences usable and a retry enables the switch', async () => {
  const user = userEvent.setup({ document })
  mount()

  await view().findByText("Couldn't read the notification settings")
  assert.ok(view().getByText('Host unreachable'))
  assert.equal(isDisabled('Enable notifications'), true)
  assert.equal(isDisabled('Failed runs'), false)

  await user.click(view().getByRole('button', { name: 'Retry' }))

  await waitFor(() => assert.equal(isDisabled('Enable notifications'), false))
  assert.equal(view().queryByText("Couldn't read the notification settings"), null)
  assert.equal(view().queryByRole('button', { name: 'Retry' }), null)
  assert.equal(reads, 2)
})
