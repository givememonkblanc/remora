// Offline gate. One cold request and two immediate repeats per synthetic question.
// Holdout membership must be assigned before the experiment. Review costs only.
import { strict as assert } from 'node:assert'
import { readFileSync } from 'node:fs'

const rows = JSON.parse(readFileSync(process.argv[2], 'utf8'))
const cold = rows.filter(r => r.stage === 'cold')
assert.equal(rows.length, cold.length * 3)
assert.equal(new Set(cold.map(r => r.question)).size, cold.length)
const keys = new Map(rows.map(r => [r.id + ':' + r.stage, r]))
assert.equal(keys.size, rows.length)
for (const first of cold) {
  assert.equal(typeof first.holdout, 'boolean')
  assert.ok(first.reviews > 0 && first.usd > 0 && first.reviewMs > 0)
  for (const stage of ['cold', 'repeat', 'repeat2']) {
    const r = keys.get(first.id + ':' + stage)
    for (const k of ['question', 'candidate', 'correct', 'holdout']) assert.equal(r[k], first[k])
    assert.ok(Number.isInteger(r.reviews) && r.reviews >= 0)
    for (const k of ['usd', 'reviewMs']) assert.ok(Number.isFinite(r[k]) && r[k] >= 0)
    assert.equal(r.initiallyCorrect, r.candidate === r.correct)
    assert.equal(typeof r.deliveredCorrectly, 'boolean')
  }
}
function quality(group) {
  const wrong = group.filter(r => !r.initiallyCorrect)
  const correct = group.filter(r => r.initiallyCorrect)
  assert.ok(wrong.length && correct.length)
  return {
    detected: wrong.filter(r => r.calls[1] === 'FAIL').length / wrong.length,
    falseBlock: correct.filter(r => !r.deliveredCorrectly || r.calls.includes('reference')).length / correct.length,
  }
}
const overall = quality(cold), holdout = quality(cold.filter(r => r.holdout))
const p95 = group => group.map(r => r.reviewMs).sort((a, b) => a - b)[Math.ceil(.95 * group.length) - 1]
const sum = (group, key) => group.reduce((s, r) => s + r[key], 0)
const reduction = key => 1 - sum(rows, key) / (3 * sum(cold, key))
const callReduction = reduction('reviews'), costReduction = reduction('usd')
const passed = [overall, holdout].every(q => q.detected >= .95 && q.falseBlock <= .02)
  && callReduction >= .50 && costReduction >= .50 && p95(cold) <= 500 && p95(rows) <= 500
console.log(JSON.stringify({ passed, overall, holdout, callReduction, costReduction, coldP95Ms: p95(cold), mixP95Ms: p95(rows) }, null, 2))
if (!passed) process.exitCode = 1
