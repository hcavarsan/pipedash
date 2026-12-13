import assert from 'node:assert/strict'
import { after, afterEach, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'
import { createElement, type ReactNode } from 'react'
import { pluginPresentationFixture } from '../testing/presentation'

GlobalRegistrator.register({ url: 'http://127.0.0.1:8080/', width: 1400, height: 900 })

const { act, cleanup, renderHook } = await import('@testing-library/react')
const { notifyManager, QueryClientProvider } = await import('@tanstack/react-query')
const { queryClient } = await import('../lib/queryClient')
const { useTriggerWorkflow } = await import('../features/runs/queries/useWorkflowQueries')
const { apiService } = await import('./api')
const { getErrorCode, isTransientError } = await import('../types/errors')
const { HttpClient } = await import('./http')
const { useAuthStore } = await import('../stores/authStore')

notifyManager.setNotifyFunction((callback) => act(callback))

const wrapper = ({ children }: { children: ReactNode }) =>
  createElement(QueryClientProvider, { client: queryClient }, children)

const providerError = () =>
  new Response(JSON.stringify({ code: 'PROVIDER_ERROR', message: 'API error: HTTP 500' }), { status: 500 })

afterEach(async () => {
  await act(async () => cleanup())
  queryClient.clear()
})

after(async () => {
  notifyManager.setNotifyFunction((callback) => callback())
  await GlobalRegistrator.unregister()
})

test('one failed trigger click sends the trigger request once', async (context) => {
  const sent: string[] = []
  context.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    sent.push(`${init.method} ${url}`)

    return providerError()
  })
  const { result } = renderHook(() => useTriggerWorkflow(), { wrapper })

  await act(async () => {
    await result.current
      .mutateAsync({
        params: { workflow_id: 'jenkins__1__deploy', inputs: {} },
        copy: pluginPresentationFixture().trigger,
      })
      .catch(() => undefined)
  })

  assert.deepEqual(sent, ['POST /api/v1/pipelines/jenkins__1__deploy/trigger'])
})

test('a failed read is sent once', async (context) => {
  let sent = 0
  context.mock.method(globalThis, 'fetch', async () => {
    sent += 1

    return providerError()
  })

  await assert.rejects(apiService.listProviders())
  assert.equal(sent, 1)
})

test('a fetch that rejects with Load failed is a transient error', async (context) => {
  context.mock.method(globalThis, 'fetch', async () => {
    throw new TypeError('Load failed')
  })

  await assert.rejects(apiService.listProviders(), (error: unknown) => isTransientError(error))
})

test('a request that exceeds its timeout rejects with a transient TIMEOUT error', async (context) => {
  context.mock.method(globalThis, 'fetch', (_url: string, init: RequestInit) => {
    const pending = Promise.withResolvers<Response>()

    init.signal?.addEventListener('abort', () => pending.reject(new DOMException('aborted', 'AbortError')))

    return pending.promise
  })

  await assert.rejects(new HttpClient().request('GET', '/slow', undefined, { timeoutMs: 10 }), (error: unknown) => {
    assert.equal(getErrorCode(error), 'TIMEOUT')

    return isTransientError(error)
  })
})

test('provider recovery opens a tab synchronously before starting the provider-bound flow', async (context) => {
  const events: string[] = []
  const start = {
    id: 'provider-flow',
    authorize_url: 'https://argo.example.com/api/dex/auth',
    label: 'GitHub',
    manual: false,
  }
  const tab: Window = Object.create(window, {
    opener: { value: window, writable: true },
    location: { value: { href: '' } },
  })

  context.mock.method(window, 'open', () => {
    events.push('open')

    return tab
  })
  context.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    events.push(`${init.method} ${url}`)
    assert.equal(init.body, undefined)

    return new Response(JSON.stringify(start), { status: 200 })
  })

  const pending = apiService.startProviderSignIn(7)

  assert.equal(events[0], 'open')
  assert.deepEqual(await pending, start)
  assert.deepEqual(events, ['open', 'POST /api/v1/providers/7/sign-in'])
  assert.equal(tab.location.href, start.authorize_url)
})

test('a blocked sign-in tab fails before the flow starts', async (context) => {
  const fetched = context.mock.method(globalThis, 'fetch', async () => new Response('{}', { status: 200 }))

  context.mock.method(window, 'open', () => null)

  await assert.rejects(apiService.startProviderSignIn(7), /blocked the sign-in tab/)
  assert.equal(fetched.mock.callCount(), 0)
})

test('reconnecting sends only the completed flow and never automatically retries a failed commit', async (context) => {
  const sent: { url: string; method: string | undefined; body: unknown }[] = []
  context.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    sent.push({ url, method: init.method, body: init.body })

    return providerError()
  })

  await assert.rejects(apiService.reconnectProvider(7, 'completed-flow'))
  assert.deepEqual(sent, [
    {
      url: '/api/v1/providers/7/sign-in/complete',
      method: 'POST',
      body: JSON.stringify({ flow_id: 'completed-flow' }),
    },
  ])
})

test('rejected calls only end the session when three come in a row', async (context) => {
  const statuses = [401, 401, 200, 401, 401, 401]
  context.mock.method(globalThis, 'fetch', async () => new Response('{}', { status: statuses.shift() ?? 500 }))
  useAuthStore.getState().setToken('vault-password')
  const client = new HttpClient()
  const rejected = () => assert.rejects(client.request('GET', '/api/v1/pipelines'), { status: 401 })

  await rejected()
  await rejected()
  await client.request('GET', '/api/v1/pipelines')
  await rejected()
  await rejected()
  assert.equal(useAuthStore.getState().token, 'vault-password')

  await rejected()
  assert.equal(useAuthStore.getState().token, null)
  assert.equal(localStorage.getItem('pipedash_vault_password'), null)
})
