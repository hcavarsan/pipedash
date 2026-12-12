import assert from 'node:assert/strict'
import { after, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'

GlobalRegistrator.register({ width: 1200, height: 800 })

Object.assign(window, {
  __TAURI_OS_PLUGIN_INTERNALS__: { platform: 'linux' },
  __TAURI_INTERNALS__: {
    invoke: async (command: string) => {
      switch (command) {
        case 'get_connection':
          return { mode: 'client', host: 'Studio', status: 'connected' }
        case 'remote_request':
          return { status: 401, body: '{}' }
        default:
          return undefined
      }
    },
  },
})

const { loadConnection } = await import('./connection')
const { HttpClient } = await import('./http')
const { useAuthStore } = await import('../stores/authStore')

after(() => GlobalRegistrator.unregister())

test('a paired client never counts rejected calls toward the logout', async () => {
  await loadConnection()
  useAuthStore.getState().setToken('vault-password')
  const client = new HttpClient()

  for (let call = 0; call < 3; call += 1) {
    await assert.rejects(client.request('GET', '/api/v1/pipelines'), { status: 401 })
  }

  assert.equal(useAuthStore.getState().token, 'vault-password')
  assert.equal(useAuthStore.getState().consecutiveFailures, 0)
})
