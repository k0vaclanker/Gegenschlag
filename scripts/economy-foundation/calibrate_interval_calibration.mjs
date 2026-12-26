#!/usr/bin/env node
// Fit and evaluate versioned post-hoc interval calibration (directional
// conformal scaling per observable evidence regime/target) from offline
// prediction JSONL + demo ground truth.
//
// Committed fixture: aggregate scale factors only (no demo/player identifiers
// or raw rows). Eval reports stay under gitignored eval/.
//
// Usage:
//   node scripts/economy-foundation/calibrate_interval_calibration.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --predictions-dir eval/economy-foundation/iter2_raw_predictions \
//     --exclude-modes rule_intervals,static_prior \
//     --out fixtures/economy-foundation/interval-calibration-2025.12.json \
//     --report-out eval/economy-foundation/interval-calibration-report.json

import fs from 'node:fs';
import path from 'node:path';

const VERSION = 'interval-conformal-2025.12.2';
const NOMINAL_COVERAGE = 0.8;
const TARGET_COVERAGE = 0.8;
const MONEY_MAX = 80000; // $16,000 cap x 5 players
const TARGETS = [
  ['pre', 'team_pre_buy_money'],
  ['post', 'team_post_buy_money'],
  ['spent', 'team_spent'],
  ['equip', 'team_equip_value'],
  ['next', 'team_next_pre_buy_money']
];
const REGIMES = ['public', 'killfeed', 'killfeed_noisy', 'kda_only', 'kda_noisy', 'scoreboard_money', 'scoreboard_money_precise', 'scoreboard_equip_only'];

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    predDir: 'eval/economy-foundation/iter2_raw_predictions',
    excludeModes: ['rule_intervals', 'static_prior'],
    out: 'fixtures/economy-foundation/interval-calibration-2025.12.json',
    reportOut: 'eval/economy-foundation/interval-calibration-report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions-dir') args.predDir = next();
    else if (a === '--exclude-modes')
      args.excludeModes = next().split(',').map(s => s.trim()).filter(Boolean);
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
        const nextVals = Object.values(team.players || {}).map(p => p.nextPreBuyMoney);
        const teamNext =
          nextVals.length && nextVals.every(v => v != null)
            ? nextVals.reduce((a, b) => a + b, 0)
            : null;
        truth.set(`${demo.slug}|${r.round}|${side}`, {
          demo: demo.slug,
          round: r.round,
          side,
          pre: team.totals.preBuyMoney,
          post: team.totals.postBuyMoney,
          spent: team.totals.spent,
          equip: team.totals.equipValue,
          next: teamNext
        });
      }
    }
  }
  return truth;
}

function inferRegime(record) {
  if (typeof record.intervalRegime === 'string' && REGIMES.includes(record.intervalRegime)) {
    return record.intervalRegime;
  }
  const evidence = (record.evidence || []).join('+');
  if (evidence.includes('scoreboard_equip_only')) return 'scoreboard_equip_only';
  if (evidence.includes('scoreboard_money_oracle')) return 'scoreboard_money_precise';
  if (evidence.includes('scoreboard_money')) return 'scoreboard_money';
  if (evidence.includes('killfeed_noisy') || evidence.includes('killfeed_heavy_noise')) return 'killfeed_noisy';
  if (evidence.includes('killfeed')) return 'killfeed';
  if (evidence.includes('scoreboard_kda_noisy')) return 'kda_noisy';
  if (evidence.includes('scoreboard_kda')) return 'kda_only';
  return 'public';
}

function collectSamples(gt, predDir, excludeModes) {
  const files = fs
    .readdirSync(predDir)
    .filter(f => f.endsWith('.jsonl'))
    .map(f => ({ file: f, mode: f.slice(0, -'.jsonl'.length) }))
    .filter(({ mode }) => !excludeModes.includes(mode))
    .sort((a, b) => a.mode.localeCompare(b.mode));
  const samples = [];
  const modeCounts = {};
  for (const { file, mode } of files) {
    let count = 0;
    for (const line of fs.readFileSync(path.join(predDir, file), 'utf8').split('\n')) {
      if (!line.trim()) continue;
      const record = JSON.parse(line);
      const row = gt.get(`${record.demo}|${record.round}|${record.side}`);
      if (!row) continue;
      const regime = inferRegime(record);
      for (const [target, targetKey] of TARGETS) {
        const truth = row[target];
        if (truth == null) continue;
        const pred = record.targets?.[targetKey];
        if (!pred || !Number.isFinite(pred.point)) continue;
        if (!Number.isFinite(pred.low) || !Number.isFinite(pred.high)) continue;
        if (pred.low > pred.high) continue;
        samples.push({
          mode,
          regime,
          target,
          demo: row.demo,
          point: pred.point,
          low: pred.low,
          high: pred.high,
          truth
        });
        count += 1;
      }
    }
    modeCounts[mode] = count;
  }
  return { samples, modeCounts };
}

function quantile(values, q) {
  if (!values.length) return 1.0;
  const sorted = [...values].sort((a, b) => a - b);
  const n = sorted.length;
  const idx = Math.min(n - 1, Math.max(0, Math.ceil(q * (n + 1)) - 1));
  return sorted[idx];
}

function emptyGroup() {
  return { lower: [], upper: [], intervals: 0 };
}

// Directional conformal scales: lower/upper tail quantile levels are each
// 1 - (1 - targetCoverage)/2 so the two-sided interval targets coverage.
function fitScales(samples, targetCoverage) {
  const tailQ = 1 - (1 - targetCoverage) / 2;
  const groups = new Map(); // `${regime}|${target}` -> ratios
  const targetGroups = new Map(); // target -> ratios
  const ensure = (map, key) => {
    if (!map.has(key)) map.set(key, emptyGroup());
    return map.get(key);
  };
  for (const s of samples) {
    const down = s.point - s.low;
    const up = s.high - s.point;
    if (down <= 1e-9 && up <= 1e-9) continue; // exact zero-width observation
    const key = `${s.regime}|${s.target}`;
    if (down > 1e-9) {
      const ratio = (s.point - s.truth) / down;
      ensure(groups, key).lower.push(ratio);
      ensure(targetGroups, s.target).lower.push(ratio);
    }
    if (up > 1e-9) {
      const ratio = (s.truth - s.point) / up;
      ensure(groups, key).upper.push(ratio);
      ensure(targetGroups, s.target).upper.push(ratio);
    }
    ensure(groups, key).intervals += 1;
  }
  const regimes = {};
  for (const regime of REGIMES) {
    const entry = {};
    for (const [target] of TARGETS) {
      const g = groups.get(`${regime}|${target}`);
      if (!g || (!g.lower.length && !g.upper.length)) continue;
      const lower = g.lower.length ? Math.max(0, quantile(g.lower, tailQ)) : 1.0;
      const upper = g.upper.length ? Math.max(0, quantile(g.upper, tailQ)) : 1.0;
      entry[target] = {
        lower: Number(lower.toFixed(4)),
        upper: Number(upper.toFixed(4)),
        samples: g.lower.length + g.upper.length
      };
    }
    if (Object.keys(entry).length) regimes[regime] = entry;
  }
  const fallback = {};
  for (const [target] of TARGETS) {
    const g = targetGroups.get(target);
    if (!g || (!g.lower.length && !g.upper.length)) continue;
    fallback[target] = {
      lower: g.lower.length ? Number(Math.max(0, quantile(g.lower, tailQ)).toFixed(4)) : 1.0,
      upper: g.upper.length ? Number(Math.max(0, quantile(g.upper, tailQ)).toFixed(4)) : 1.0,
      samples: g.lower.length + g.upper.length
    };
  }
  return { regimes, fallback };
}

function fitGlobalTargetScales(samples, targetCoverage) {
  const tailQ = 1 - (1 - targetCoverage) / 2;
  const byTarget = new Map();
  for (const s of samples) {
    if (!byTarget.has(s.target)) byTarget.set(s.target, { lower: [], upper: [] });
    const g = byTarget.get(s.target);
    const down = s.point - s.low;
    const up = s.high - s.point;
    if (down > 1e-9) g.lower.push((s.point - s.truth) / down);
    if (up > 1e-9) g.upper.push((s.truth - s.point) / up);
  }
  const fallback = {};
  for (const [target] of TARGETS) {
    const g = byTarget.get(target);
    if (!g) continue;
    fallback[target] = {
      lower: Number(Math.max(0, quantile(g.lower, tailQ)).toFixed(4)),
      upper: Number(Math.max(0, quantile(g.upper, tailQ)).toFixed(4)),
      samples: g.lower.length + g.upper.length
    };
  }
  return { regimes: {}, fallback };
}

function scaleFor(model, regime, target) {
  return (
    model.regimes?.[regime]?.[target] ||
    model.fallback?.[target] || { lower: 1, upper: 1 }
  );
}

function applyScale(sample, scale) {
  if (sample.low === sample.high && sample.low === sample.point) {
    return { low: sample.low, high: sample.high };
  }
  const down = Math.max(0, sample.point - sample.low);
  const up = Math.max(0, sample.high - sample.point);
  let low = Math.round(sample.point - scale.lower * down);
  let high = Math.round(sample.point + scale.upper * up);
  low = Math.min(sample.point, Math.max(0, Math.min(MONEY_MAX, low)));
  high = Math.max(sample.point, Math.max(0, Math.min(MONEY_MAX, high)));
  return { low, high };
}

function metricsAccumulator() {
  return { n: 0, covered: 0, widthSum: 0, absSum: 0, byGroup: {} };
}

function addMetric(acc, sample) {
  const covered = sample.truth >= sample.low && sample.truth <= sample.high ? 1 : 0;
  const width = sample.high - sample.low;
  const abs = Math.abs(sample.point - sample.truth);
  acc.n += 1;
  acc.covered += covered;
  acc.widthSum += width;
  acc.absSum += abs;
  const key = `${sample.regime}|${sample.target}`;
  const g = (acc.byGroup[key] ||= { n: 0, covered: 0, widthSum: 0, absSum: 0 });
  g.n += 1;
  g.covered += covered;
  g.widthSum += width;
  g.absSum += abs;
}

function finalizeMetrics(acc) {
  const summarize = g => ({
    n: g.n,
    coverage: g.n ? round4(g.covered / g.n) : null,
    meanWidth: g.n ? round2(g.widthSum / g.n) : null,
    mae: g.n ? round2(g.absSum / g.n) : null
  });
  const byGroup = {};
  for (const [key, g] of Object.entries(acc.byGroup).sort(([a], [b]) => a.localeCompare(b))) {
    byGroup[key] = summarize(g);
  }
  return { overall: summarize(acc), byRegimeTarget: byGroup };
}

function evaluate(samples, model) {
  const acc = metricsAccumulator();
  for (const s of samples) {
    const scale = model ? scaleFor(model, s.regime, s.target) : { lower: 1, upper: 1 };
    const interval = model ? applyScale(s, scale) : { low: s.low, high: s.high };
    addMetric(acc, { ...s, low: interval.low, high: interval.high });
  }
  return finalizeMetrics(acc);
}

function groupedByRegimeTarget(samples) {
  const map = new Map();
  for (const s of samples) {
    const key = `${s.regime}|${s.target}`;
    if (!map.has(key)) map.set(key, []);
    map.get(key).push(s);
  }
  return map;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: node scripts/economy-foundation/calibrate_interval_calibration.mjs [--ground-truth-dir dir] [--predictions-dir dir] [--exclude-modes a,b] [--out fixture.json] [--report-out report.json]'
    );
    process.exit(0);
  }
  const gt = loadGroundTruth(args.gtDir);
  const { samples, modeCounts } = collectSamples(gt, args.predDir, args.excludeModes);
  if (!samples.length) throw new Error('no interval prediction samples found');
  const demos = [...new Set(samples.map(s => s.demo))].sort();
  const modes = Object.keys(modeCounts).sort();

  // Full fit (committed fixture; aggregate scales only).
  const fullModel = fitScales(samples, TARGET_COVERAGE);
  const fixture = {
    version: VERSION,
    nominalCoverage: NOMINAL_COVERAGE,
    targetCoverage: TARGET_COVERAGE,
    regimes: fullModel.regimes,
    fallback: fullModel.fallback,
    notes: [
      'Fitted offline from demo ground truth + raw particle-estimator predictions across evidence/noise modes; aggregate conformal directional tail quantiles only (no identifiers/raw rows).',
      `Procedure: per observable evidence regime and target, lower/upper interval tail scales are empirical quantiles at level 1-(1-targetCoverage)/2 over normalized residuals; exact zero-width rules/direct intervals are left unchanged.`
    ]
  };
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(fixture, null, 2) + '\n');

  // Baselines and full-fit in-sample summary.
  const rawMetrics = evaluate(samples, null);
  const fullFitMetrics = evaluate(samples, fullModel);

  // Leave-one-demo-out (honest held-out coverage/width).
  const lodoAcc = metricsAccumulator();
  const lodoGlobalAcc = metricsAccumulator();
  for (const heldDemo of demos) {
    const train = samples.filter(s => s.demo !== heldDemo);
    const test = samples.filter(s => s.demo === heldDemo);
    const foldModel = fitScales(train, TARGET_COVERAGE);
    const globalModel = fitGlobalTargetScales(train, TARGET_COVERAGE);
    for (const s of test) {
      const raw = { ...s };
      const foldScale = scaleFor(foldModel, s.regime, s.target);
      const interval = applyScale(raw, foldScale);
      addMetric(lodoAcc, { ...raw, low: interval.low, high: interval.high });
      const globalScale = scaleFor(globalModel, s.regime, s.target);
      const globalInterval = applyScale(raw, globalScale);
      addMetric(lodoGlobalAcc, { ...raw, low: globalInterval.low, high: globalInterval.high });
    }
  }

  // Per-regime/target raw vs LODO table for quick inspection.
  const groups = groupedByRegimeTarget(samples);
  const table = [];
  for (const key of [...groups.keys()].sort()) {
    const [regime, target] = key.split('|');
    const raw = rawMetrics.byRegimeTarget[key];
    const lodo = evaluate(
      groups.get(key),
      // Report full-fit in-sample? No: use LODO per demo for this group.
      null
    ).overall;
    // Compute LODO subset metrics for this group from per-demo folds.
    const acc = metricsAccumulator();
    for (const heldDemo of demos) {
      const train = samples.filter(s => s.demo !== heldDemo);
      const foldModel = fitScales(train, TARGET_COVERAGE);
      for (const s of groups.get(key).filter(x => x.demo === heldDemo)) {
        const interval = applyScale(s, scaleFor(foldModel, regime, target));
        const g = (acc.byGroup[key] ||= { n: 0, covered: 0, widthSum: 0, absSum: 0 });
        const covered = s.truth >= interval.low && s.truth <= interval.high ? 1 : 0;
        g.n += 1;
        g.covered += covered;
        g.widthSum += interval.high - interval.low;
        g.absSum += Math.abs(s.point - s.truth);
      }
    }
    const loc = acc.byGroup[key];
    table.push({
      regime,
      target,
      n: raw.n,
      rawCoverage: raw.coverage,
      rawMeanWidth: raw.meanWidth,
      lodoCoverage: loc?.n ? round4(loc.covered / loc.n) : null,
      lodoMeanWidth: loc?.n ? round2(loc.widthSum / loc.n) : null,
      mae: raw.mae
    });
    void lodo;
  }

  const report = {
    generatedBy: 'scripts/economy-foundation/calibrate_interval_calibration.mjs',
    version: VERSION,
    fixture: args.out,
    nominalCoverage: NOMINAL_COVERAGE,
    targetCoverage: TARGET_COVERAGE,
    predictionModes: modes,
    modeSampleCounts: modeCounts,
    demoCount: demos.length,
    sampleCount: samples.length,
    raw: rawMetrics,
    fullFitInSample: fullFitMetrics,
    lodo: finalizeMetrics(lodoAcc),
    lodoGlobalTargetOnly: finalizeMetrics(lodoGlobalAcc),
    byRegimeTarget: table,
    fittedScales: fullModel
  };
  fs.mkdirSync(path.dirname(path.resolve(args.reportOut)), { recursive: true });
  fs.writeFileSync(args.reportOut, JSON.stringify(report, null, 2) + '\n');

  console.log(
    JSON.stringify(
      {
        fixture: args.out,
        report: args.reportOut,
        samples: samples.length,
        demos: demos.length,
        rawOverall: rawMetrics.overall,
        lodoOverall: report.lodo.overall,
        lodoGlobalOnlyOverall: report.lodoGlobalTargetOnly.overall,
        fullFitInSampleOverall: fullFitMetrics.overall
      },
      null,
      2
    )
  );
}

main();
