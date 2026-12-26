#!/usr/bin/env node
// Fit and evaluate versioned conformal interval calibration for post-match team
// smoothing predictions.
//
// Reads smoothing evaluation JSONL files emitted by economy-smoothing-eval
// (one file per scenario, lines include evidenceClass/statePrior/priorSource/
// priorVariant) + demo ground truth. Committed fixture contains aggregate
// directional scale factors only (no player identifiers, demo names or raw
// rows); eval report stays under gitignored eval/.
//
// Usage:
//   node scripts/economy-foundation/calibrate_smoothing_intervals.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --predictions-dir eval/economy-foundation/smoothing_ablation \
//     --fit-variants ratio_pre,ratio_post \
//     --out fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json \
//     --report-out eval/economy-foundation/smoothing-interval-calibration-report.json

import fs from 'node:fs';
import path from 'node:path';

const VERSION = 'smoothing-interval-conformal-2025.12.2';
const NOMINAL_COVERAGE = 0.8;
const TARGET_COVERAGE = 0.8;
const MONEY_MAX = 80000;
const MIN_SAMPLES = 30;
const TEAM_TARGETS = [
  ['pre', 'team_pre_buy_money'],
  ['post', 'team_post_buy_money'],
  ['spent', 'team_spent'],
  ['end_cash', 'team_end_cash']
];
const PLAYER_TEAM_TARGETS = [
  ['player_team_pre', 'team_pre_buy_money'],
  ['player_team_post', 'team_post_buy_money'],
  ['player_team_spent', 'team_spent'],
  ['player_team_end_cash', 'team_end_cash']
];
const PLAYER_TARGETS = [
  ['player_pre', 'pre_buy_money', 'pre'],
  ['player_post', 'post_buy_money', 'post'],
  ['player_spent', 'spent', 'spent'],
  ['player_end_cash', 'end_cash', 'end_cash']
];
const LEVELS = [
  'evidence_state_prior_target',
  'state_prior_target',
  'evidence_target',
  'target'
];

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    predDir: 'eval/economy-foundation/smoothing_ablation',
    fitVariants: ['ratio_pre', 'ratio_post'],
    out: 'fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json',
    reportOut: 'eval/economy-foundation/smoothing-interval-calibration-report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions-dir') args.predDir = next();
    else if (a === '--fit-variants') args.fitVariants = next().split(',').map(s => s.trim()).filter(Boolean);
    else if (a === '--out') args.out = next();
    else if (a === '--report-out') args.reportOut = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

const round4 = v => (v == null || !Number.isFinite(v) ? null : Number(v.toFixed(4)));
const round2 = v => (v == null || !Number.isFinite(v) ? null : Number(v.toFixed(2)));

function loadGroundTruth(dir) {
  const index = JSON.parse(fs.readFileSync(path.join(dir, 'index.json'), 'utf8'));
  const truth = new Map();
  for (const demo of index.demos) {
    const gt = JSON.parse(fs.readFileSync(path.join(dir, `${demo.slug}.json`), 'utf8'));
    for (const r of gt.rounds) {
      for (const side of ['CT', 'T']) {
        const team = r.teams?.[side];
        if (!team) continue;
        const players = {};
        let endSum = 0;
        let known = 0;
        for (const [id, p] of Object.entries(team.players || {})) {
          const end = Number(p.predictedNextMoney);
          if (Number.isFinite(end)) {
            endSum += end;
            known += 1;
          }
          players[id] = {
            id,
            name: p.name,
            pre: p.preBuyMoney,
            post: p.postBuyMoney,
            spent: p.spent,
            end_cash: Number.isFinite(end) ? end : null
          };
        }
        truth.set(`${demo.slug}|${r.round}|${side}`, {
          demo: demo.slug,
          round: r.round,
          side,
          pre: team.totals.preBuyMoney,
          post: team.totals.postBuyMoney,
          spent: team.totals.spent,
          end_cash: known ? endSum : null,
          players
        });
      }
    }
  }
  return truth;
}

function lookupPlayer(players, key) {
  if (players[key]) return players[key];
  return Object.values(players).find(p => p.id === key || p.name === key) || null;
}

function collectSamples(gt, predDir) {
  const files = fs
    .readdirSync(predDir)
    .filter(f => f.endsWith('.jsonl'))
    .sort();
  const samples = [];
  for (const file of files) {
    const scenario = file.replace(/\.jsonl$/, '');
    for (const line of fs.readFileSync(path.join(predDir, file), 'utf8').split('\n')) {
      if (!line.trim()) continue;
      const record = JSON.parse(line);
      const row = gt.get(`${record.demo}|${record.round}|${record.side}`);
      if (!row) continue;
      const evidence = record.evidenceClass || 'prior_only';
      const statePrior = !!record.statePrior;
      const priorSource = record.priorSource || 'static_bucket';
      const priorVariant = record.priorVariant || null;
      const pushSample = (target, pred, truth) => {
        if (!pred || !Number.isFinite(pred.point)) return;
        if (!Number.isFinite(pred.low) || !Number.isFinite(pred.high)) return;
        if (pred.low > pred.high) return;
        if (truth == null || !Number.isFinite(Number(truth))) return;
        samples.push({
          scenario,
          evidence,
          statePrior,
          priorSource,
          priorVariant,
          target,
          demo: row.demo,
          point: pred.point,
          low: pred.low,
          high: pred.high,
          truth: Number(truth)
        });
      };
      const teamTargetSet = record.playerMode ? PLAYER_TEAM_TARGETS : TEAM_TARGETS;
      for (const [target, key] of teamTargetSet) {
        const truthKey = target.startsWith('player_team_') ? target.slice('player_team_'.length) : target;
        pushSample(target, record.targets?.[key], row[truthKey]);
      }
      const playerPreds = record.targets?.players;
      if (playerPreds && typeof playerPreds === 'object') {
        for (const [playerKey, playerPred] of Object.entries(playerPreds)) {
          const playerTruth = lookupPlayer(row.players || {}, playerKey);
          if (!playerTruth) continue;
          for (const [target, predKey, truthKey] of PLAYER_TARGETS) {
            pushSample(target, playerPred?.[predKey], playerTruth[truthKey]);
          }
        }
      }
    }
  }
  return { samples, files };
}

function quantile(values, q) {
  if (!values.length) return 1.0;
  const sorted = [...values].sort((a, b) => a - b);
  const n = sorted.length;
  const idx = Math.min(n - 1, Math.max(0, Math.ceil(q * (n + 1)) - 1));
  return sorted[idx];
}

function levelKey(level, s) {
  const state = s.statePrior ? 'state' : 'ratio';
  switch (level) {
    case 'evidence_state_prior_target':
      return `${s.evidence}|${state}|${s.target}`;
    case 'state_prior_target':
      return `${state}|${s.target}`;
    case 'evidence_target':
      return `${s.evidence}|${s.target}`;
    case 'target':
      return s.target;
    default:
      throw new Error(`unknown level ${level}`);
  }
}

function fitScales(samples, targetCoverage) {
  const tailQ = 1 - (1 - targetCoverage) / 2;
  const groups = new Map();
  for (const level of LEVELS) {
    for (const s of samples) {
      const down = s.point - s.low;
      const up = s.high - s.point;
      if (down <= 1e-9 && up <= 1e-9) continue;
      const key = `${level}::${levelKey(level, s)}`;
      if (!groups.has(key)) groups.set(key, { lower: [], upper: [] });
      const g = groups.get(key);
      if (down > 1e-9) g.lower.push((s.point - s.truth) / down);
      if (up > 1e-9) g.upper.push((s.truth - s.point) / up);
    }
  }
  const levels = [];
  for (const level of LEVELS) {
    const scales = {};
    for (const [key, g] of groups.entries()) {
      if (!key.startsWith(`${level}::`)) continue;
      const total = g.lower.length + g.upper.length;
      if (total < MIN_SAMPLES) continue;
      scales[key.slice(level.length + 2)] = {
        lower: Number(Math.max(0, g.lower.length ? quantile(g.lower, tailQ) : 1.0).toFixed(4)),
        upper: Number(Math.max(0, g.upper.length ? quantile(g.upper, tailQ) : 1.0).toFixed(4)),
        samples: total
      };
    }
    if (Object.keys(scales).length) levels.push({ name: level, scales });
  }
  return { levels };
}

function scaleFor(model, s) {
  for (const level of model.levels || []) {
    const key = levelKey(level.name, s);
    const scale = level.scales?.[key];
    if (scale) return scale;
  }
  return { lower: 1, upper: 1 };
}

function applyScale(sample, scale) {
  if (sample.low === sample.high && sample.low === sample.point) {
    return { low: sample.low, high: sample.high };
  }
  const down = Math.max(0, sample.point - sample.low);
  const up = Math.max(0, sample.high - sample.point);
  const low = Math.min(
    sample.point,
    Math.max(0, Math.min(MONEY_MAX, Math.round(sample.point - scale.lower * down)))
  );
  const high = Math.max(
    sample.point,
    Math.max(0, Math.min(MONEY_MAX, Math.round(sample.point + scale.upper * up)))
  );
  return { low, high };
}

function metricsAccumulator() {
  return { n: 0, covered: 0, widthSum: 0, absSum: 0, byGroup: {} };
}

function addMetric(acc, sample, groups) {
  const covered = sample.truth >= sample.low && sample.truth <= sample.high ? 1 : 0;
  const width = sample.high - sample.low;
  const abs = Math.abs(sample.point - sample.truth);
  acc.n += 1;
  acc.covered += covered;
  acc.widthSum += width;
  acc.absSum += abs;
  for (const [name, value] of Object.entries(groups)) {
    const key = `${name}:${value}`;
    const g = (acc.byGroup[key] ||= { n: 0, covered: 0, widthSum: 0, absSum: 0 });
    g.n += 1;
    g.covered += covered;
    g.widthSum += width;
    g.absSum += abs;
  }
  const scenarioGroup = (acc.byGroup[`scenario:${sample.scenario}`] ||= {
    n: 0,
    covered: 0,
    widthSum: 0,
    absSum: 0
  });
  scenarioGroup.n += 1;
  scenarioGroup.covered += covered;
  scenarioGroup.widthSum += width;
  scenarioGroup.absSum += abs;
}

function summarize(g) {
  return {
    n: g.n,
    coverage: g.n ? round4(g.covered / g.n) : null,
    meanWidth: g.n ? round2(g.widthSum / g.n) : null,
    mae: g.n ? round2(g.absSum / g.n) : null
  };
}

function finalizeMetrics(acc) {
  const byGroup = {};
  for (const [key, g] of Object.entries(acc.byGroup).sort(([a], [b]) => a.localeCompare(b))) {
    byGroup[key] = summarize(g);
  }
  return { overall: summarize(acc), byGroup };
}

function sampleGroups(s) {
  return {
    target: s.target,
    evidence: s.evidence,
    statePrior: s.statePrior,
    scenario: s.scenario
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: node scripts/economy-foundation/calibrate_smoothing_intervals.mjs [--ground-truth-dir dir] [--predictions-dir dir] [--fit-variants v1,v2] [--out fixture.json] [--report-out report.json]'
    );
    process.exit(0);
  }
  const gt = loadGroundTruth(args.gtDir);
  const { samples: allSamples, files } = collectSamples(gt, args.predDir);
  if (!allSamples.length) throw new Error('no smoothing interval samples found');
  const fitVariants = new Set(args.fitVariants);
  const fitSamples = allSamples.filter(
    s =>
      s.priorSource === 'static_bucket' ||
      fitVariants.has(s.priorVariant) ||
      (s.priorVariant === null && s.priorSource === 'static_bucket')
  );
  const demos = [...new Set(allSamples.map(s => s.demo))].sort();

  const full = fitScales(fitSamples, TARGET_COVERAGE);
  const fixture = {
    version: VERSION,
    nominalCoverage: NOMINAL_COVERAGE,
    targetCoverage: TARGET_COVERAGE,
    levels: full.levels,
    notes: [
      'Fitted offline from post-match smoothing predictions + demo ground truth; aggregate directional conformal scales in hierarchical lookup (evidence class / causal state prior / target), no identifiers or raw rows.',
      `Fit scenarios: static prior scenarios plus causal prior variants [${args.fitVariants.join(', ')}] across public/killfeed causal priors, snapshot regimes and team/player targets; groups with fewer than ${MIN_SAMPLES} samples are omitted so runtime falls back to the next level; exact zero-width reset bands stay exact and point values never change.`
    ]
  };
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(fixture, null, 2) + '\n');

  const rawFit = metricsAccumulator();
  for (const s of fitSamples) addMetric(rawFit, s, sampleGroups(s));
  const fullFit = metricsAccumulator();
  for (const s of fitSamples) {
    const interval = applyScale(s, scaleFor(full, s));
    addMetric(fullFit, { ...s, low: interval.low, high: interval.high }, sampleGroups(s));
  }

  const lodoFitAcc = metricsAccumulator();
  const lodoAllAcc = metricsAccumulator();
  const rawAllAcc = metricsAccumulator();
  for (const s of allSamples) addMetric(rawAllAcc, s, sampleGroups(s));
  const foldModels = new Map();
  for (const held of demos) {
    const train = fitSamples.filter(s => s.demo !== held);
    foldModels.set(held, fitScales(train, TARGET_COVERAGE));
  }
  for (const s of fitSamples) {
    const fold = foldModels.get(s.demo) || full;
    const interval = applyScale(s, scaleFor(fold, s));
    addMetric(lodoFitAcc, { ...s, low: interval.low, high: interval.high }, sampleGroups(s));
  }
  for (const s of allSamples) {
    const fold = foldModels.get(s.demo) || full;
    const interval = applyScale(s, scaleFor(fold, s));
    addMetric(lodoAllAcc, { ...s, low: interval.low, high: interval.high }, sampleGroups(s));
  }

  const report = {
    generatedBy: 'scripts/economy-foundation/calibrate_smoothing_intervals.mjs',
    version: VERSION,
    fixture: args.out,
    predictionDir: args.predDir,
    fileCount: files.length,
    demoCount: demos.length,
    fitVariants: args.fitVariants,
    sampleCountAll: allSamples.length,
    sampleCountFit: fitSamples.length,
    rawFit,
    fullFitInSample: finalizeMetrics(fullFit),
    lodoFit: finalizeMetrics(lodoFitAcc),
    rawAll: finalizeMetrics(rawAllAcc),
    lodoAll: finalizeMetrics(lodoAllAcc),
    fittedLevels: full.levels.map(level => ({
      name: level.name,
      groups: Object.keys(level.scales).length
    }))
  };
  fs.mkdirSync(path.dirname(path.resolve(args.reportOut)), { recursive: true });
  fs.writeFileSync(args.reportOut, JSON.stringify(report, null, 2) + '\n');
  console.log(
    JSON.stringify(
      {
        fixture: args.out,
        report: args.reportOut,
        sampleCountFit: fitSamples.length,
        sampleCountAll: allSamples.length,
        rawFit: rawFit.overall,
        lodoFit: report.lodoFit.overall,
        rawAll: report.rawAll.overall,
        lodoAll: report.lodoAll.overall,
        fullFitInSample: report.fullFitInSample.overall,
        fittedLevels: report.fittedLevels
      },
      null,
      2
    )
  );
}

main();
