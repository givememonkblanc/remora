// Bun examples/selective-check.mjs /absolute/path/to/remora
// Local gateway test. The source of truth is the application's synthetic shipment record.
// No paid API, model capability estimate, or external network needed.
import { strict as assert } from 'node:assert'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const dir = mkdtempSync(join(tmpdir(), 'remora-contract-'))
function write(name, text) {
  const path = join(dir, name)
  writeFileSync(path, text, { mode: 0o600 })
  return path
}
const buyer = { full: crypto.randomUUID(), local: crypto.randomUUID() }
const operator = crypto.randomUUID()
const ids = ['small', 'reference', 'reviewer']
const records = Array.from({ length: 256 }, (_, index) => ({
  id: 'S-' + (1000 + index),
  previous: 'D-' + (index + 1),
  current: 'D-' + (index + 2),
  wrong: index % 2 === 0,
}))
let record, calls
const mock = Bun.serve({
  hostname: '127.0.0.1', port: 0,
  async fetch(request) {
    if (request.method === 'GET') return Response.json({ data: ids.map(id => ({ id })) })
    const body = await request.json()
    assert(!Object.hasOwn(body, 'remora_verify'))
    calls.push(body.model)
    let content = body.model === 'small' && record.wrong ? record.previous : record.current
    if (body.model === 'reviewer') {
      assert.equal(body.response_format.type, 'json_schema')
      const { answer } = JSON.parse(body.messages[1].content)
      content = JSON.stringify({ fact: record.current, verdict: answer === record.current ? 'PASS' : 'FAIL' })
    }
    return Response.json({
      model: body.model, choices: [{ message: { content }, finish_reason: 'stop' }],
      usage: { prompt_tokens: 30, completion_tokens: 5 },
    })
  },
})
function offer(trustExpectedAnswers) {
  return {
    strategy: 'adaptive', inputNanoUsd: 5000, outputNanoUsd: 5000, minMarginBps: 0,
    arena: {
      role: 'fin', runId: crypto.randomUUID(), total: 8, passed: { small: 8, reference: 8, reviewer: 8 },
      qualityReference: 'reference', semanticJudge: 'reviewer', structuredJudge: true, trustExpectedAnswers,
    },
  }
}
const config = {
  port: 0, tokenFile: write('operator', operator), customerKeyFiles: { full: write('full', buyer.full), local: write('local', buyer.local) },
  stateFile: join(dir, 'ledger.sqlite'),
  models: ids.map((id, i) => ({
    id, baseUrl: 'http://127.0.0.1:' + mock.port + '/v1', inputMicroUsd: i + 1, outputMicroUsd: i + 1,
  })),
  aliases: { full: ids, local: ids },
  rules: {
    full: { requestLimit: records.length, models: { full: offer(false) } },
    local: { requestLimit: records.length, models: { local: offer(true) } },
  },
}
const proc = spawn(process.argv[2], ['route', write('config.json', JSON.stringify(config))], {
  env: { HOME: dir }, stdio: ['ignore', 'pipe', 'inherit'],
})
try {
  const base = await new Promise((resolve, reject) => {
    proc.once('error', reject)
    proc.once('exit', () => reject(Error('startup failed')))
    proc.stdout.once('data', b => resolve('http://' + b.toString().match(/127\.0\.0\.1:\d+/)[0]))
  })
  const rows = []
  for (const [index, item] of records.entries()) {
    record = item
    const content = 'Shipment ' + record.id + '. Old dock ' + record.previous +
      '. Confirmed dock ' + record.current + '. Return only the confirmed dock ID.'
    for (const model of (index % 4 < 2 ? ['full', 'local'] : ['local', 'full'])) {
      calls = []
      const start = performance.now()
      const res = await fetch(base + '/v1/chat/completions', {
        method: 'POST', headers: { authorization: 'Bearer ' + buyer[model], 'content-type': 'application/json' },
        body: JSON.stringify({ model, messages: [{ role: 'user', content }], remora_verify: { answer: record.current } }),
      })
      const reply = await res.json()
      const ms = performance.now() - start
      assert.equal(res.status, 200, JSON.stringify(reply))
      assert.equal(reply.choices[0].message.content, record.current)
      const expected = record.wrong ? ['small', 'reference'] : ['small']
      if (model === 'full') expected.push('reviewer')
      assert.deepEqual(calls, expected)
      rows.push({ id: record.id, model, wrong: record.wrong, calls, ms })
    }
  }
  const metrics = await (await fetch(base + '/metrics', { headers: { authorization: 'Bearer ' + operator } })).json()
  const { semanticLocal, semanticReviews, semanticReused } = metrics.models.find(m => m.id === 'reviewer')
  assert.equal(semanticLocal, records.length)
  assert.equal(semanticReviews, records.length)
  assert.equal(semanticReused, 0)
  const admin = async path => (await fetch(base + '/admin/' + path, {
    headers: { authorization: 'Bearer ' + operator },
  })).json()
  const { customers } = await admin('ledger')
  const { observed } = await admin('kpi')
  assert.equal(observed.attempts, rows.reduce((n, row) => n + row.calls.length, 0))
  assert.equal(observed.reviews, semanticReviews)
  assert.equal(observed.fallbacks, rows.filter(row => row.wrong).length)
  for (const field of ['reportedCostNanoUsd', 'reportedInputTokens', 'reportedOutputTokens'])
    assert.equal(observed[field], customers.reduce((n, c) => n + c[field], 0))
  const summary = {}
  for (const mode of ['full', 'local']) {
    const group = rows.filter(r => r.model === mode)
    const times = group.map(r => r.ms).sort((a,b) => a-b)
    const bill = customers.find(c => c.customer === mode)
    assert.equal(bill.charged, records.length)
    assert.equal(bill.pending + bill.unmetered + bill.unknownCosts, 0)
    summary[mode] = {
      tokens: bill.reportedInputTokens + bill.reportedOutputTokens,
      costNanoUsd: bill.reportedCostNanoUsd,
      cases: group.length, wrongDetected: group.filter(r => r.wrong && r.calls.includes('reference')).length,
      correctBlocked: group.filter(r => !r.wrong && r.calls.includes('reference')).length,
      reviews: group.filter(r => r.calls.includes('reviewer')).length, p95Ms: times[Math.ceil(times.length * .95) - 1],
    }
  }
  const saved = k => 100 * (summary.full[k] - summary.local[k]) / summary.full[k]
  const savings = { tokenSavingsPct: saved('tokens'), costSavingsPct: saved('costNanoUsd') }
  console.log(JSON.stringify({ summary, savings, semanticLocal, semanticReviews, semanticReused, rows }, null, 2))
} finally {
  proc.kill()
  mock.stop(true)
  rmSync(dir, { recursive: true, force: true })
}
