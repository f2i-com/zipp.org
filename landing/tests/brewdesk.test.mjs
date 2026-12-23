import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { LocalBackendTransport } from '../public/container-demo/runtime/softn.js'
import { readZip } from '../scripts/build-embed-starter.mjs'

// FastRoute parses its route table on the first request. A successful boot alone
// missed a preg_split failure on (*SKIP)(*F) that made every endpoint return 500.
test('BrewDesk opens a cafe and queues an order through PHP and SQLite Wasm', async (t) => {
  const demo = new URL('../public/container-demo/', import.meta.url)
  const files = readZip(readFileSync(new URL('bundles/brewdesk.softn', demo)))
  const textFiles = Object.fromEntries(files.map(({ name, data }) => [name, data.toString('utf8')]))
  const { id, backend, databases } = JSON.parse(textFiles['manifest.json'])
  assert.equal(backend.runtime, 'php')
  const app = new LocalBackendTransport({
    appId: id, backend, databases, textFiles, persistStorage: false,
    runtimeUrl: fileURLToPath(new URL('runtime/', demo)),
  })
  t.after(() => app.dispose())

  async function request(path, expectedStatus, input) {
    const method = input ? 'POST' : 'GET'
    const { status, body } = await app.fetch({
      path, method, headers: input ? { 'Content-Type': 'application/json' } : {},
      body: JSON.stringify(input),
    })
    const text = new TextDecoder().decode(body)
    assert.equal(status, expectedStatus, `${method} ${path} returned ${status}: ${text.slice(0, 500)}`)
    return JSON.parse(text)
  }

  const session = await request('/api/session', 200)
  assert.equal(session.access, 'setup')
  assert.equal(session.me.userId, 'sandbox-owner')
  assert.equal((await request('/api/menu', 409)).code, 'setup_required')

  await request('/api/setup', 201, { business_name: 'Test Cafe', owner_name: 'Taylor', load_sample: true })
  const { items } = await request('/api/menu', 200)
  const coffee = items.find(item => item.item_name === 'Flat White')
  assert.ok(coffee?.price_cents > 0, 'sample menu includes a priced Flat White')
  const { order } = await request('/api/orders', 201, {
    items: [{ name: coffee.item_name, price_cents: coffee.price_cents, qty: 2 }],
  })
  assert.equal(order.total_cents, 2 * coffee.price_cents)
  const { tickets } = await request('/api/tickets', 200)
  assert.equal(tickets.filter(ticket => ticket.order_id === order.id && ticket.status === 'Queued').length, 2)
})
