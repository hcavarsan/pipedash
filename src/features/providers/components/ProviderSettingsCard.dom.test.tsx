import assert from 'node:assert/strict'
import { after, afterEach, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'
import type { ProviderSummary } from '../../../types/providers'

GlobalRegistrator.register()

const { cleanup, fireEvent, render } = await import('@testing-library/react')
const { MantineProvider } = await import('@mantine/core')
const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
const { MemoryRouter } = await import('react-router-dom')
const { queryKeys } = await import('../../../lib/queryKeys')
const { useProviderStore } = await import('../../../stores/providerStore')
const { providerSummaryFixture } = await import('../../../testing/fixtures')
const { ProviderSettingsCard } = await import('./ProviderSettingsCard')

const client = new QueryClient()

afterEach(() => {
  cleanup()
  client.clear()
  useProviderStore.getState().closeEditProviderModal()
})

after(async () => {
  await GlobalRegistrator.unregister()
})

function card(provider: ProviderSummary) {
  return (
    <MantineProvider>
      <QueryClientProvider client={client}>
        <MemoryRouter>
          <ProviderSettingsCard
            provider={provider}
            statusPagesEnabled={false}
            now={Date.now()}
            editing={false}
            onStartEditing={() => {}}
            onFinishEditing={() => {}}
          />
        </MemoryRouter>
      </QueryClientProvider>
    </MantineProvider>
  )
}

for (const mobile of [false, true]) {
  const layout = mobile ? 'mobile' : 'web'
  test(`token expiry opens the provider editor and clears on update in ${layout} settings`, (t) => {
    t.mock.getter(navigator, 'userAgent', () => (mobile ? 'iPhone' : 'Desktop'))
    client.setQueryData(queryKeys.plugins.list(), [])
    const provider = providerSummaryFixture({ id: 73 })
    const warning = { expires_at: '2030-04-03T00:00:00Z', message: 'Token expires on', action_label: 'Replace token' }
    const view = render(card({ ...provider, token_expiry_warning: warning }))
    const formatter = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone: 'UTC' })
    const date = formatter.format(Date.UTC(2030, 3, 3))
    assert.ok(view.getByText(mobile ? 'Edit provider' : 'Edit'))
    assert.ok(view.getByText(`Token expires on ${date}`))
    fireEvent.click(view.getByRole('button', { name: /Replace token/ }))
    assert.equal(useProviderStore.getState().editProviderId, 73)
    view.rerender(card(provider))
    assert.equal(view.queryByText(/Token expires on/), null)
    assert.equal(view.queryByText('Replace token'), null)
  })
}
