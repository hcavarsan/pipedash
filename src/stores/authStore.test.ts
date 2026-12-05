import assert from 'node:assert/strict'
import { after, beforeEach, test } from 'node:test'

import { GlobalRegistrator } from '@happy-dom/global-registrator'

GlobalRegistrator.register()
after(() => GlobalRegistrator.unregister())

const { useAuthStore } = await import('./authStore')

const auth = () => useAuthStore.getState()

beforeEach(() => auth().setToken('vault-password'))

test('two rejected calls keep the token and the third clears it and the stored password', () => {
  assert.equal(auth().incrementFailure(), false)
  assert.equal(auth().incrementFailure(), false)
  assert.equal(auth().token, 'vault-password')
  assert.equal(localStorage.getItem('pipedash_vault_password'), 'vault-password')

  assert.equal(auth().incrementFailure(), true)

  assert.equal(auth().token, null)
  assert.equal(localStorage.getItem('pipedash_vault_password'), null)
})

test('a working call in between starts the count over', () => {
  auth().incrementFailure()
  auth().incrementFailure()
  auth().resetFailures()
  auth().incrementFailure()
  auth().incrementFailure()

  assert.equal(auth().token, 'vault-password')
})
