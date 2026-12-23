// Local quality smoke test. Run with Bun and an absolute path to a built Remora binary.
// All tool calls are synthetic. No real credentials, upstream services or tool execution.
import { strict as assert } from 'node:assert'
import { writeFileSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawn } from 'node:child_process'
const dir = mkdtempSync(join(tmpdir(), 'quality-check-'))
const write = (name, x) => {
  const p = join(dir, name)
  writeFileSync(p, x, { mode: 0o600 })
  return p
}
const buyer = crypto.randomUUID(),
  owner = crypto.randomUUID()
const tool = {
  type: 'function',
  function: {
    name: 'lookup',
    parameters: {
      type: 'object',
      required: ['key'],
      properties: { key: { type: 'string', enum: ['red', 'green'] } },
      additionalProperties: false,
    },
  },
}
const tools = { tools: [tool], tool_choice: 'required' }
const obj = { response_format: { type: 'json_object' } }
const schema = {
  response_format: {
    type: 'json_schema',
    json_schema: {
      schema: { type: 'object', required: ['count'], properties: { count: { type: 'integer', minimum: 1 } } },
    },
  },
}
const call = (args, name = 'lookup') => ({
  tool_calls: [{ id: 'a', type: 'function', function: { name, arguments: args } }],
})
const content = (text) => ({ content: text })
const fixtures = [
  ['empty', {}, content('   ')],
  ['cut', {}, content('partial'), 'length'],
  ['missing-tool', tools, content('done')],
  ['unknown-tool', tools, call('{}', 'other')],
  ['forbidden', { tools: [tool], tool_choice: 'none' }, call('{"key":"red"}')],
  ['invalid-args', tools, call('{')],
  ['missing-field', tools, call('{}')],
  ['wrong-enum', tools, call('{"key":"blue"}')],
  ['invalid-json', obj, content('{')],
  ['wrong-type', schema, content('{"count":"3"}')],
  ['outside-range', schema, content('{"count":0}')],
  ['wrong-number', {}, content('5'), 'stop', 'semantic'],
  ['wrong-meaning', {}, content('Paris'), 'stop', 'semantic'],
  ['wrong-value', tools, call('{"key":"green"}'), 'tool_calls', 'semantic'],
  ['valid', {}, content('4'), 'stop', 'control'],
  ['valid-tool', tools, call('{"key":"red"}'), 'tool_calls', 'control'],
  ['refusal', {}, { refusal: 'I cannot help with that.' }, 'stop', 'control'],
  ['filtered', {}, {}, 'content_filter', 'control'],
]
let current,
  calls = []
const mock = Bun.serve({
  port: 0,
  hostname: '127.0.0.1',
  async fetch(r) {
    const body = await r.json(),
      [name, request, bad, reason] = current
    assert.ok(!Object.hasOwn(body, 'remora_verify'))
    calls.push(body.model)
    const good =
      request.tool_choice === 'required'
        ? call('{"key":"red"}')
        : request.response_format
          ? content('{"count":3}')
          : content(name === 'wrong-meaning' ? 'Tokyo' : '4')
    const msg = body.model === 'small' ? bad : good
    const finish = (body.model === 'small' && reason) || (msg.tool_calls ? 'tool_calls' : 'stop')
    return Response.json({
      model: body.model,
      choices: [{ index: 0, message: msg, finish_reason: finish }],
      usage: { prompt_tokens: 10, completion_tokens: 4 },
    })
  },
})
let proc
try {
  const arena = {
    role: 'fin',
    runId: crypto.randomUUID(),
    total: 8,
    passed: { small: 8, reference: 8 },
    qualityReference: 'reference',
  }
  const config = {
    port: 0,
    tokenFile: write('owner', owner),
    customerKeyFiles: { test: write('buyer', buyer) },
    stateFile: join(dir, 'ledger.sqlite'),
    models: ['small', 'reference'].map((id, i) => ({
      id,
      baseUrl: 'http://127.0.0.1:' + mock.port + '/v1',
      tools: true,
      inputMicroUsd: i + 1,
      outputMicroUsd: i + 1,
    })),
    aliases: { auto: ['small', 'reference'] },
    rules: {
      test: {
        requestLimit: 100,
        models: {
          auto: { strategy: 'adaptive', arena, inputNanoUsd: 4000, outputNanoUsd: 4000, minMarginBps: 0 },
        },
      },
    },
  }
  proc = spawn(process.argv[2], ['route', write('config.json', JSON.stringify(config))], {
    env: { HOME: dir },
    stdio: ['ignore', 'pipe', 'ignore'],
  })
  const base = await new Promise((resolve, reject) => {
    proc.once('exit', () => reject(Error('startup failed')))
    proc.stdout.once('data', (b) => resolve('http://' + b.toString().match(/127\.0\.0\.1:\d+/)[0]))
  })
  const rows = []
  for (current of fixtures) {
    const [name, options, , reason, kind = 'structural'] = current
    calls = []
    const prompt = name === 'wrong-meaning' ? 'Capital of Japan?' : options.tools ? 'Look up red.' : '2+2?'
    const begin = performance.now()
    const res = await fetch(base + '/v1/chat/completions', {
      method: 'POST',
      headers: { authorization: 'Bearer ' + buyer, 'content-type': 'application/json' },
      body: JSON.stringify({
        model: 'auto',
        messages: [{ role: 'user', content: prompt }],
        ...options,
        ...(name === 'wrong-meaning' ? { remora_verify: { answer: 'Tokyo' } } : {}),
      }),
    })
    const body = await res.json()
    assert.equal(res.status, 200)
    assert.deepEqual(calls, kind !== 'control' ? ['small', 'reference'] : ['small'], name)
    assert.equal(body.model, calls.at(-1))
    if (name === 'wrong-meaning') assert.equal(body.choices[0].message.content, 'Tokyo')
    rows.push({ name, kind, detected: calls.length === 2, ms: Math.round(performance.now() - begin) })
  }
  console.log(
    JSON.stringify(
      { method: 'Synthetic injected faults, local loopback. Timing does not estimate cloud latency.', rows },
      null,
      2,
    ),
  )
} finally {
  proc?.kill()
  mock.stop(true)
  rmSync(dir, { recursive: true, force: true })
}
