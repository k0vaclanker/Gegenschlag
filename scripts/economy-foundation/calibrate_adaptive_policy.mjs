#!/usr/bin/env node
// Fit the versioned adaptive strategy-selection policy fixture from offline
// generic-foundation predictions + demo ground truth, and simulate causal
// online bandit adaptation per demo (leave-one-demo-out priors + online
// updates + neutral-start online learning).
//
// Committed fixture contains aggregate context stats only (no player IDs,
// names, raw rows or demo identifiers). Simulation artifacts stay gitignored
// under eval/.
//
// Usage:
//   node scripts/economy-foundation/calibrate_adaptive_policy.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --observables eval/enemy-economy/observables.jsonl \
//     --predictions-dir eval/economy-foundation/predictions \
//     --modes public,killfeed \
//     --out fixtures/economy-foundation/adaptive-2025.12.json \
//     --report-out eval/economy-foundation/adaptive-simulation.json

import fs from 'node:fs';
import path from 'node:path';

const ARMS = [
  'generic-rules',
  'enemy-economy-particle',
  'enemy-economy-intervals',
  'static-prior'
];
const CONFIG = {
  version: 'adaptive-2025.12.1',
  discount: 0.97,
  exploration: 0.15,
  temperature: 0.08,
  minContextSamples: 4.0,
  errorScale: 16000.0,
  coverageMissPenalty: 0.05,
  priorCount: 1.0
};

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    observables: 'eval/enemy-economy/observables.jsonl',
    predDir: 'eval/economy-foundation/predictions',
    modes: ['public'],
    out: 'fixtures/economy-foundation/adaptive-2025.12.json',
    reportOut: 'eval/economy-foundation/adaptive-simulation.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--observables') args.observables = next();
    else if (a === '--predictions-dir') args.predDir = next();
    else if (a === '--modes') args.modes = next().split(',').map(s => s.trim()).filter(Boolean);
    else if (a === '--out') args.out = next();
    else if (a === '--report-out') args.reportOut = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
const round = (v, d = 3) => v == null || !Number.isFinite(v) ? null : Number(v.toFixed(d));

function roundBucket(pub) {
  const round = pub.round;
  const startMoney = pub.expectedStartMoney;
  if (startMoney === 800 || round === 1 || round === 13) return 'pistol';
  if (round >= 25) return 'ot';
  const offset = ((round - 1) % 12) + 1;
  if (offset <= 3) return 'early';
  if (offset >= 11) return 'late';
  return 'mid';
}

function evidenceForMode(mode) {
  if (mode === 'public') return ['direct_players', 'public', 'roster'];
  if (mode === 'killfeed') return ['direct_players', 'killfeed', 'public', 'roster'];
  if (mode === 'scoreboard_kda') return ['direct_players', 'public', 'roster', 'scoreboard_kda'];
  if (mode === 'scoreboard_money_oracle') return ['direct_players', 'public', 'roster', 'scoreboard_money'];
  if (mode === 'all') return ['direct_players', 'killfeed', 'public', 'roster', 'scoreboard_kda', 'scoreboard_money'];
  return [mode];
}

function makeContext(pub, side, role, mode) {
  const opp = side === 'CT' ? 'T' : 'CT';
  const diff = (pub.scoreBefore?.[side] ?? 0) - (pub.scoreBefore?.[opp] ?? 0);
  const scoreState = diff > 0 ? 'leading' : diff < 0 ? 'trailing' : 'tied';
  const streak = pub.lossStreakBefore?.[side] ?? 0;
  const streakBin = streak >= 4 ? '4plus' : String(Math.max(0, streak));
  const evidence = evidenceForMode(mode).join('+');
  const bucket = roundBucket(pub);
  return {
    keys: [
      `${side}|${bucket}|${scoreState}|${streakBin}|${role}|${evidence}`,
      `${side}|${bucket}|${role}|${evidence}`,
      `${side}|${role}|${evidence}`,
      '*'
    ],
    coarseKey: `${side}|${bucket}|${role}|${evidence}`,
    sideKey: `${side}|${role}|${evidence}`
  };
}

function rewardFromSample(sample) {
  const errs = sample.errors.filter(v => v != null && Number.isFinite(v));
  const absError = errs.length ? errs.reduce((a, b) => a + b, 0) / errs.length : CONFIG.errorScale;
  const accuracy = clamp(1 - Math.max(0, absError) / CONFIG.errorScale, 0, 1);
  const coverageFraction = sample.coverages.length
    ? sample.coverages.reduce((a, b) => a + b, 0) / sample.coverages.length
    : 1;
  const missPenalty = CONFIG.coverageMissPenalty * (1 - coverageFraction);
  return clamp(accuracy * (1 - missPenalty), 0, 1);
}

function loadGroundTruth(dir) {
  const index = JSON.parse(fs.readFileSync(path.join(dir, 'index.json'), 'utf8'));
  const truth = new Map();
  for (const demo of index.demos) {
    const gt = JSON.parse(fs.readFileSync(path.join(dir, `${demo.slug}.json`), 'utf8'));
    for (const r of gt.rounds) {
      for (const side of ['CT', 'T']) {
        const team = r.teams[side];
        if (!team) continue;
        const nextVals = Object.values(team.players || {}).map(p => p.nextPreBuyMoney);
        const teamNext = nextVals.length && nextVals.every(v => v != null) ? nextVals.reduce((a, b) => a + b, 0) : null;
        truth.set(`${demo.slug}|${r.round}|${side}`, {
          demo: demo.slug,
          round: r.round,
          side,
          pre: team.totals.preBuyMoney,
          post: team.totals.postBuyMoney,
          spent: team.totals.spent,
          equip: team.totals.equipValue,
          next: teamNext,
          tag: team.structureTag
        });
      }
    }
  }
  return truth;
}

function loadPublicContexts(file) {
  const map = new Map();
  for (const line of fs.readFileSync(file, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    const record = JSON.parse(line);
    const key = `${record.demo}|${record.round}`;
    if (!map.has(key)) map.set(key, record.publicBefore);
  }
  return map;
}

function loadPredictionFile(file) {
  const map = new Map();
  if (!fs.existsSync(file)) return map;
  for (const line of fs.readFileSync(file, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    const p = JSON.parse(line);
    map.set(`${p.demo}|${p.round}|${p.side}`, p);
  }
  return map;
}

function metricSample(pred, truth) {
  const targets = pred?.targets || {};
  const pairs = [
    ['pre', 'team_pre_buy_money', truth.pre],
    ['post', 'team_post_buy_money', truth.post],
    ['equip', 'team_equip_value', truth.equip],
    ['next', 'team_next_pre_buy_money', truth.next]
  ];
  const errors = [];
  const coverages = [];
  let tagCorrect = null;
  for (const [_, targetKey, truthVal] of pairs) {
    if (truthVal == null) continue;
    const target = targets[targetKey];
    if (!target || !Number.isFinite(target.point)) {
      errors.push(12000);
      coverages.push(0);
      continue;
    }
    errors.push(Math.abs(target.point - truthVal));
    const hasInterval = Number.isFinite(target.low) && Number.isFinite(target.high);
    coverages.push(hasInterval && truthVal >= target.low && truthVal <= target.high ? 1 : 0);
  }
  const tagTarget = targets.team_buy_tag;
  if (tagTarget && truth.tag) {
    tagCorrect = tagTarget.point === truth.tag;
  }
  return { errors, coverages, tagCorrect };
}

function fmtContextKeys(keys) {
  return keys.map(k => k);
}

function newPolicy(arms, contexts = {}, global = {}) {
  return {
    config: { ...CONFIG },
    arms: [...arms],
    contexts,
    global,
    updates: 0,
    recent: []
  };
}

function clonePolicy(policy) {
  return JSON.parse(JSON.stringify(policy));
}

function emptyStats() {
  return { weight: 0, weightedReward: 0, count: 0 };
}

function meanReward(stats) {
  return stats && stats.weight > 0 ? stats.weightedReward / stats.weight : 0;
}

function armStatsFor(policy, contextKeys, arm) {
  for (const key of contextKeys) {
    const stats = policy.contexts?.[key]?.[arm];
    if (stats && stats.count >= policy.config.minContextSamples) {
      return { stats, key };
    }
  }
  for (const key of contextKeys.slice(0, Math.max(0, contextKeys.length - 1))) {
    const stats = policy.contexts?.[key]?.[arm];
    if (stats && stats.count > 0) {
      return { stats, key };
    }
  }
  const global = policy.global?.[arm] || emptyStats();
  return { stats: global, key: '*' };
}

function utilities(policy, contextKeys) {
  const statsList = [];
  let totalCount = 0;
  let resolvedKey = '*';
  for (const arm of policy.arms) {
    const { stats, key } = armStatsFor(policy, contextKeys, arm);
    resolvedKey = key;
    const count = Math.max(0, stats.count || 0);
    totalCount += count + policy.config.priorCount;
    statsList.push({
      arm,
      count,
      mean: count > 0 ? meanReward(stats) : 0.5,
      trained: count > 0
    });
  }
  const utilities = {};
  for (const item of statsList) {
    const bonus = policy.config.exploration * Math.sqrt(
      Math.log(totalCount + 1) / (item.count + policy.config.priorCount + 1)
    );
    utilities[item.arm] = item.mean + bonus;
  }
  const maxU = Math.max(...Object.values(utilities));
  const temperature = Math.max(policy.config.temperature, 1e-6);
  const exp = {};
  let sum = 0;
  for (const [arm, u] of Object.entries(utilities)) {
    exp[arm] = Math.exp((u - maxU) / temperature);
    sum += exp[arm];
  }
  const probs = {};
  for (const [arm, val] of Object.entries(exp)) probs[arm] = sum > 0 ? val / sum : 1 / policy.arms.length;
  return { utilities, probs, resolvedKey };
}

// Deterministic SplitMix64 matching core Rng for reproducible selection.
class Rng {
  constructor(seed) {
    this.state = BigInt.asUintN(64, BigInt(seed) + 0x9E3779B97F4A7C15n);
  }
  nextU64() {
    const mask = (1n << 64n) - 1n;
    this.state = BigInt.asUintN(64, this.state + 0x9E3779B97F4A7C15n);
    let z = this.state;
    z = BigInt.asUintN(64, (z ^ (z >> 30n)) * 0xBF58476D1CE4E5B9n);
    z = BigInt.asUintN(64, (z ^ (z >> 27n)) * 0x94D049BB133111EBn);
    return BigInt.asUintN(64, z ^ (z >> 31n)) & mask;
  }
  nextF64() {
    return Number(this.nextU64() >> 11n) * (1 / 9007199254740992);
  }
  below(n) {
    if (n <= 0) return 0;
    return Number(this.nextU64() % BigInt(n));
  }
  weightedIndex(weights) {
    const total = weights.reduce((s, w) => s + (Number.isFinite(w) && w > 0 ? w : 0), 0);
    if (total <= 0) return this.below(weights.length);
    let draw = this.nextF64() * total;
    for (let i = 0; i < weights.length; i++) {
      const w = Number.isFinite(weights[i]) && weights[i] > 0 ? weights[i] : 0;
      if (w <= 0) continue;
      draw -= w;
      if (draw <= 0) return i;
    }
    return Math.max(0, weights.length - 1);
  }
}

function fnv1a(text) {
  let hash = 0xcbf29ce484222325n;
  const mask = (1n << 64n) - 1n;
  for (const byte of Buffer.from(text, 'utf8')) {
    hash ^= BigInt(byte);
    hash = BigInt.asUintN(64, hash * 0x100000001b3n) & mask;
  }
  return hash;
}

function mixSeed(a, b) {
  let x = BigInt.asUintN(64, (BigInt(a) + 0x9E3779B97F4A7C15n) ^ ((BigInt(b) << 17n) | (BigInt(b) >> 47n)));
  x = BigInt.asUintN(64, (x ^ (x >> 30n)) * 0xBF58476D1CE4E5B9n);
  x = BigInt.asUintN(64, (x ^ (x >> 27n)) * 0x94D049BB133111EBn);
  return BigInt.asUintN(64, x ^ (x >> 31n));
}

function selectArm(policy, contextKeys, seed) {
  const { probs } = utilities(policy, contextKeys);
  const rng = new Rng(seed);
  const weights = policy.arms.map(arm => probs[arm] || 0);
  const idx = rng.weightedIndex(weights);
  return policy.arms[idx] || policy.arms[0];
}

function observeReward(policy, contextKeys, arm, reward, weight = 1) {
  if (!policy.arms.includes(arm)) policy.arms.push(arm);
  const discount = policy.config.discount;
  const apply = (stats) => {
    stats.weight = stats.weight * discount + weight;
    stats.weightedReward = stats.weightedReward * discount + reward * weight;
    stats.count = stats.count * discount + 1;
  };
  const keys = contextKeys.slice(0, 2);
  for (const key of keys) {
    if (!policy.contexts[key]) policy.contexts[key] = {};
    if (!policy.contexts[key][arm]) policy.contexts[key][arm] = emptyStats();
    apply(policy.contexts[key][arm]);
  }
  if (!policy.global[arm]) policy.global[arm] = emptyStats();
  apply(policy.global[arm]);
  policy.updates += 1;
}

function addStats(map, key, arm, reward, weight = 1) {
  if (!map[key]) map[key] = {};
  if (!map[key][arm]) map[key][arm] = emptyStats();
  const stats = map[key][arm];
  stats.weight += weight;
  stats.weightedReward += reward * weight;
  stats.count += 1;
}

function buildPolicyFromSamples(samples, arms) {
  const contexts = {};
  const global = {};
  for (const sample of samples) {
    const reward = rewardFromSample(sample);
    for (const key of [sample.context.coarseKey, sample.context.sideKey]) {
      addStats(contexts, key, sample.arm, reward);
    }
    addStats(global, '*', sample.arm, reward);
  }
  const globalArms = {};
  for (const arm of arms) {
    globalArms[arm] = global['*']?.[arm] || emptyStats();
  }
  return newPolicy(arms, contexts, globalArms);
}

function metricsAccumulator() {
  return {
    n: 0,
    errors: { pre: [], post: [], equip: [], next: [] },
    coverage: { pre: [], post: [], equip: [], next: [] },
    tagCorrect: 0,
    tagN: 0,
    selections: {}
  };
}

function addSimStep(acc, selectedArm, sample, pred, truth) {
  acc.n += 1;
  acc.selections[selectedArm] = (acc.selections[selectedArm] || 0) + 1;
  const targets = pred?.targets || {};
  for (const [metric, key, truthVal] of [
    ['pre', 'team_pre_buy_money', truth.pre],
    ['post', 'team_post_buy_money', truth.post],
    ['equip', 'team_equip_value', truth.equip],
    ['next', 'team_next_pre_buy_money', truth.next]
  ]) {
    if (truthVal == null) continue;
    const target = targets[key];
    if (target && Number.isFinite(target.point)) {
      acc.errors[metric].push(Math.abs(target.point - truthVal));
      if (Number.isFinite(target.low) && Number.isFinite(target.high)) {
        acc.coverage[metric].push(truthVal >= target.low && truthVal <= target.high ? 1 : 0);
      }
    }
  }
  const tag = targets.team_buy_tag?.point;
  if (tag && truth.tag) {
    acc.tagN += 1;
    if (tag === truth.tag) acc.tagCorrect += 1;
  }
}

function finalizeMetrics(acc) {
  const mae = (arr) => arr.length ? round(arr.reduce((a, b) => a + b, 0) / arr.length, 1) : null;
  const cov = (arr) => arr.length ? round(arr.reduce((a, b) => a + b, 0) / arr.length, 3) : null;
  return {
    n: acc.n,
    preMae: mae(acc.errors.pre),
    postMae: mae(acc.errors.post),
    equipMae: mae(acc.errors.equip),
    nextMae: mae(acc.errors.next),
    coverage: {
      pre: cov(acc.coverage.pre),
      post: cov(acc.coverage.post),
      equip: cov(acc.coverage.equip),
      next: cov(acc.coverage.next)
    },
    tagAccuracy: acc.tagN ? round(acc.tagCorrect / acc.tagN, 3) : null,
    selections: acc.selections
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/economy-foundation/calibrate_adaptive_policy.mjs [--ground-truth-dir dir] [--observables file] [--predictions-dir dir] [--modes public,killfeed] [--out fixture.json] [--report-out report.json]');
    process.exit(0);
  }
  const truth = loadGroundTruth(args.gtDir);
  const publicContexts = loadPublicContexts(args.observables);
  const samples = []; // { mode, role, demo, round, side, arm, context, pred, truth, errors, coverages, reward }
  const demos = new Set();
  for (const mode of args.modes) {
    const modeDir = path.join(args.predDir, mode);
    for (const role of ['enemy', 'own']) {
      const predMaps = {};
      for (const arm of ARMS) {
        const file = path.join(modeDir, role === 'own' ? `${arm}_own.jsonl` : `${arm}.jsonl`);
        predMaps[arm] = loadPredictionFile(file);
      }
      const keys = new Set();
      for (const arm of ARMS) for (const key of predMaps[arm].keys()) keys.add(key);
      for (const key of [...keys].sort()) {
        const truthRow = truth.get(key);
        if (!truthRow) continue;
        const pub = publicContexts.get(`${truthRow.demo}|${truthRow.round}`);
        if (!pub) continue;
        demos.add(truthRow.demo);
        const ctx = makeContext(pub, truthRow.side, role, mode);
        for (const arm of ARMS) {
          const pred = predMaps[arm].get(key);
          if (!pred) continue;
          const sample = {
            mode,
            role,
            demo: truthRow.demo,
            round: truthRow.round,
            side: truthRow.side,
            key,
            arm,
            context: ctx,
            pred,
            truth: truthRow,
            ...metricSample(pred, truthRow)
          };
          sample.reward = rewardFromSample(sample);
          samples.push(sample);
        }
      }
    }
  }
  if (!samples.length) throw new Error('no prediction/truth samples found');
  const policy = buildPolicyFromSamples(samples, ARMS);
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(policy, null, 2) + '\n');

  // Fixed-arm metrics (all modes/roles combined + per mode/role).
  const armMetricsOverall = {};
  const armMetricsByModeRole = {};
  for (const arm of ARMS) {
    const acc = metricsAccumulator();
    for (const sample of samples) {
      if (sample.arm !== arm) continue;
      addSimStep(acc, arm, sample, sample.pred, sample.truth);
    }
    armMetricsOverall[arm] = finalizeMetrics(acc);
  }
  for (const mode of args.modes) {
    for (const role of ['enemy', 'own']) {
      const key = `${mode}|${role}`;
      armMetricsByModeRole[key] = {};
      for (const arm of ARMS) {
        const acc = metricsAccumulator();
        for (const sample of samples) {
          if (sample.mode !== mode || sample.role !== role || sample.arm !== arm) continue;
          addSimStep(acc, arm, sample, sample.pred, sample.truth);
        }
        armMetricsByModeRole[key][arm] = finalizeMetrics(acc);
      }
    }
  }

  // Causal simulation per demo with leave-one-demo-out priors and online updates.
  const simConfigs = {
    fixed_priors_lodo: { online: false, neutralStart: false },
    online_adaptive_lodo: { online: true, neutralStart: false },
    online_from_neutral: { online: true, neutralStart: true }
  };
  const simulation = {};
  for (const [configName, cfg] of Object.entries(simConfigs)) {
    simulation[configName] = {
      overall: metricsAccumulator(),
      byModeRole: {}
    };
  }
  for (const mode of args.modes) {
    for (const role of ['enemy', 'own']) {
      const modeRoleKey = `${mode}|${role}`;
      for (const name of Object.keys(simulation)) {
        simulation[name].byModeRole[modeRoleKey] = metricsAccumulator();
      }
      const byDemo = new Map();
      for (const sample of samples) {
        if (sample.mode !== mode || sample.role !== role) continue;
        if (!byDemo.has(sample.demo)) byDemo.set(sample.demo, []);
        byDemo.get(sample.demo).push(sample);
      }
      for (const [demo, demoRows] of byDemo) {
        // Leave-one-demo-out priors for this mode/role.
        const trainSamples = samples.filter(s => s.demo !== demo && s.mode === mode && s.role === role);
        const lodoPolicy = buildPolicyFromSamples(trainSamples, ARMS);
        const policies = {
          fixed_priors_lodo: clonePolicy(lodoPolicy),
          online_adaptive_lodo: clonePolicy(lodoPolicy),
          online_from_neutral: newPolicy(ARMS)
        };
        const perStep = new Map();
        for (const sample of demoRows) {
          if (!perStep.has(sample.key)) perStep.set(sample.key, {});
          perStep.get(sample.key)[sample.arm] = sample;
        }
        const orderedKeys = [...perStep.keys()].sort((a, b) => {
          const [da, ra] = a.split('|');
          const [db, rb] = b.split('|');
          const raN = Number(ra), rbN = Number(rb);
          return raN - rbN || a.localeCompare(b);
        });
        for (const recordKey of orderedKeys) {
          const armSamples = perStep.get(recordKey);
          const truthRow = Object.values(armSamples)[0].truth;
          const ctx = Object.values(armSamples)[0].context;
          for (const [configName, cfg] of Object.entries(simConfigs)) {
            const policy = policies[configName];
            const seed = mixSeed(
              fnv1a(`${demo}|${mode}|${role}`),
              mixSeed(BigInt(truthRow.round), mixSeed(fnv1a(truthRow.side), fnv1a(role)))
            );
            const selectedArm = selectArm(policy, ctx.keys, seed);
            const sample = armSamples[selectedArm] || armSamples[Object.keys(armSamples)[0]];
            addSimStep(simulation[configName].overall, selectedArm, sample, sample.pred, sample.truth);
            addSimStep(simulation[configName].byModeRole[modeRoleKey], selectedArm, sample, sample.pred, sample.truth);
            if (cfg.online) {
              observeReward(policy, ctx.keys, selectedArm, sample.reward, 1);
            }
          }
        }
      }
    }
  }
  const finalizeSim = (sim) => ({
    overall: finalizeMetrics(sim.overall),
    byModeRole: Object.fromEntries(
      Object.entries(sim.byModeRole).map(([k, acc]) => [k, finalizeMetrics(acc)])
    )
  });
  const report = {
    generatedBy: 'scripts/economy-foundation/calibrate_adaptive_policy.mjs',
    fixture: args.out,
    modes: args.modes,
    roles: ['enemy', 'own'],
    arms: ARMS,
    demoCount: demos.size,
    sampleCount: samples.length,
    config: CONFIG,
    policyContextCount: Object.keys(policy.contexts).length,
    fixedArmsOverall: armMetricsOverall,
    fixedArmsByModeRole: armMetricsByModeRole,
    simulations: Object.fromEntries(
      Object.entries(simulation).map(([name, sim]) => [name, finalizeSim(sim)])
    ),
    caveats: [
      'Offline causal simulation replays recorded demo predictions; online feedback assumes trusted observations are available each round (use as upper bound for feedback-rich regimes).',
      'Priors in fixed_priors_lodo/online_adaptive_lodo exclude the evaluated demo (leave-one-demo-out); online_from_neutral starts with no historical context stats.',
      'No real player identifiers/names/demo names are written to the committed policy fixture; report stays under gitignored eval/.',
      'Default scenario/arm choice remains a bounded statistical prior, not a guarantee of live accuracy.'
    ]
  };
  fs.mkdirSync(path.dirname(path.resolve(args.reportOut)), { recursive: true });
  fs.writeFileSync(args.reportOut, JSON.stringify(report, null, 2) + '\n');
  console.log(JSON.stringify({
    fixture: args.out,
    report: args.reportOut,
    demoCount: report.demoCount,
    sampleCount: report.sampleCount,
    policyContextCount: report.policyContextCount,
    fixedArmsOverall: report.fixedArmsOverall,
    simulationOverall: Object.fromEntries(Object.entries(report.simulations).map(([k, v]) => [k, v.overall]))
  }, null, 2));
}

main();
