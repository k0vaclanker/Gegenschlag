#!/usr/bin/env node
// Fit and evaluate versioned hierarchical forecast expected-interval
// conformal calibration.
//
// Calibration keys become progressively less specific (fixture stores only
// groups with >= min samples so runtime lookup can stop at the first hit):
//   step_regime_role_bucket -> step_regime_bucket -> step_bucket
//   -> step_regime -> step_target -> target.
// `regime` is the observable evidence regime (IntervalRegime); `role` is
// own/enemy relative to the forecast perspective; `bucket` is the
// uncalibrated interval relative-width bucket `(high-low)/max(point,1)`.
//
// Reads forecast prediction JSONL trees emitted by economy-foundation-eval
// (`<dir>/forecast/<policy>/h<h>/<mode>/<arm>[_own].jsonl`) and demo ground
// truth. Committed fixture contains aggregate directional scale factors only
// (no player identifiers, demo names or raw rows); eval report stays under
// gitignored eval/.

import fs from 'node:fs';
import path from 'node:path';

const VERSION = 'forecast-interval-conformal-2025.12.1';
const NOMINAL_COVERAGE = 0.8;
const TARGET_COVERAGE = 0.8;
const MONEY_MAX = 80000;
const WIDTH_THRESHOLDS = [1.2, 1.9, 2.7];
const MIN_SAMPLES = 30;
const TARGETS = [
  ['pre', 'team_pre_buy_money'],
  ['post', 'team_post_buy_money'],
  ['spent', 'team_spent'],
  ['equip', 'team_equip_value']
];
const LEVELS = [
  'step_regime_role_bucket',
  'step_regime_bucket',
  'step_bucket',
  'step_regime',
  'step_target',
  'target'
];

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    predDir: 'eval/economy-foundation/iter3_raw_mixture_predictions',
    policies: ['calibrated', 'speculative'],
    out: 'fixtures/economy-foundation/forecast-interval-calibration-2025.12.json',
    reportOut: 'eval/economy-foundation/forecast-interval-calibration-report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions-dir') args.predDir = next();
    else if (a === '--policies') args.policies = next().split(',').map(s => s.trim()).filter(Boolean);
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
        truth.set(`${demo.slug}|${r.round}|${side}`, {
          demo: demo.slug,
          round: r.round,
          side,
          pre: team.totals.preBuyMoney,
          post: team.totals.postBuyMoney,
          spent: team.totals.spent,
          equip: team.totals.equipValue
        });
      }
    }
  }
  return truth;
}

// Observable evidence regime matching core IntervalRegime::from_frame for the
// evidence modes represented in the evaluation corpus.
function evidenceRegime(mode) {
  if (mode.includes('scoreboard_equip_only')) return 'scoreboard_equip_only';
  if (mode.includes('scoreboard_money')) return 'scoreboard_money';
  if (mode.includes('killfeed')) return 'killfeed';
  if (mode.includes('kda')) return 'kda_only';
  return 'public';
}

function widthBucket(relw) {
  let b = 0;
  for (const th of WIDTH_THRESHOLDS) if (relw > th) b += 1;
  return b;
}

function collectSamples(gt, predDir, policies) {
  const samples = [];
  const files = [];
  for (const policy of policies) {
    for (const horizon of [1, 2, 3, 4]) {
      const hDir = path.join(predDir, 'forecast', policy, `h${horizon}`);
      if (!fs.existsSync(hDir)) continue;
      for (const mode of fs.readdirSync(hDir).sort()) {
        const modeDir = path.join(hDir, mode);
        if (!fs.statSync(modeDir).isDirectory()) continue;
        for (const file of fs.readdirSync(modeDir).sort()) {
          if (!file.endsWith('.jsonl')) continue;
          const arm = file.replace(/\.jsonl$/, '').replace(/_own$/, '');
          const role = file.endsWith('_own.jsonl') ? 'own' : 'enemy';
          const full = path.join(modeDir, file);
          files.push(full);
          for (const line of fs.readFileSync(full, 'utf8').split('\n')) {
            if (!line.trim()) continue;
            const record = JSON.parse(line);
            const row = gt.get(`${record.demo}|${record.round}|${record.side}`);
            if (!row) continue;
            const step = Number(record.forecastHorizon ?? 1);
            if (!Number.isInteger(step) || step < 1 || step > 4) continue;
            const regime = evidenceRegime(mode);
            for (const [target, targetKey] of TARGETS) {
              const pred = record.targets?.[targetKey];
              if (!pred || !Number.isFinite(pred.point)) continue;
              if (!Number.isFinite(pred.low) || !Number.isFinite(pred.high)) continue;
              if (pred.low > pred.high) continue;
              const truth = row[target];
              if (truth == null) continue;
              const relw = Math.abs(pred.high - pred.low) / Math.max(1, Math.abs(pred.point));
              samples.push({
                policy: record.forecastPolicy,
                step,
                regime,
                role,
                arm,
                mode,
                target,
                demo: row.demo,
                point: pred.point,
                low: pred.low,
                high: pred.high,
                truth,
                relw,
                bucket: widthBucket(relw)
              });
            }
          }
        }
      }
    }
  }
  return { samples, files: files.length };
}

function quantile(values, q) {
  if (!values.length) return 1.0;
  const sorted = [...values].sort((a, b) => a - b);
  const n = sorted.length;
  const idx = Math.min(n - 1, Math.max(0, Math.ceil(q * (n + 1)) - 1));
  return sorted[idx];
}

function levelKey(level, s) {
  switch (level) {
    case 'step_regime_role_bucket':
      return `${s.step}|${s.regime}|${s.role}|${s.target}|${s.bucket}`;
    case 'step_regime_bucket':
      return `${s.step}|${s.regime}|${s.target}|${s.bucket}`;
    case 'step_bucket':
      return `${s.step}|${s.target}|${s.bucket}`;
    case 'step_regime':
      return `${s.step}|${s.regime}|${s.target}`;
    case 'step_target':
      return `${s.step}|${s.target}`;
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

function addMetric(acc, sample, key, groups) {
  const covered = sample.truth >= sample.low && sample.truth <= sample.high ? 1 : 0;
  const width = sample.high - sample.low;
  const abs = Math.abs(sample.point - sample.truth);
  acc.n += 1;
  acc.covered += covered;
  acc.widthSum += width;
  acc.absSum += abs;
  const add = (map, groupKey) => {
    const g = (map[groupKey] ||= { n: 0, covered: 0, widthSum: 0, absSum: 0 });
    g.n += 1;
    g.covered += covered;
    g.widthSum += width;
    g.absSum += abs;
  };
  add(acc.byGroup, key);
  for (const [name, value] of Object.entries(groups)) {
    if (!acc.byGroup[`${name}:${value}`]) acc.byGroup[`${name}:${value}`] = { n: 0, covered: 0, widthSum: 0, absSum: 0 };
    add(acc.byGroup, `${name}:${value}`);
  }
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
    step: s.step,
    target: s.target,
    mode: s.mode,
    arm: s.arm,
    role: s.role,
    policy: s.policy
  };
}

function evaluateSamples(samples, model) {
  const acc = metricsAccumulator();
  for (const s of samples) {
    const key = `${s.step}|${s.target}`;
    const interval = model ? applyScale(s, scaleFor(model, s)) : { low: s.low, high: s.high };
    addMetric(acc, { ...s, low: interval.low, high: interval.high }, key, sampleGroups(s));
  }
  return finalizeMetrics(acc);
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: node scripts/economy-foundation/calibrate_forecast_intervals.mjs [--ground-truth-dir dir] [--predictions-dir dir] [--policies a,b] [--out fixture.json] [--report-out report.json]'
    );
    process.exit(0);
  }
  const gt = loadGroundTruth(args.gtDir);
  const { samples, files } = collectSamples(gt, args.predDir, args.policies);
  if (!samples.length) throw new Error('no forecast interval samples found');
  const demos = [...new Set(samples.map(s => s.demo))].sort();

  const fullModel = fitScales(samples, TARGET_COVERAGE);
  const fixture = {
    version: VERSION,
    nominalCoverage: NOMINAL_COVERAGE,
    targetCoverage: TARGET_COVERAGE,
    widthRatioThresholds: WIDTH_THRESHOLDS,
    levels: fullModel.levels,
    notes: [
      'Fitted offline from multi-horizon expected forecast intervals + demo ground truth; aggregate directional conformal tail scales in a hierarchical lookup (step/evidence-regime/role/width-bucket/target), no identifiers or raw rows.',
      'Procedure: per group, lower/upper interval tail scales are empirical quantiles at level 1-(1-targetCoverage)/2 over normalized residuals; groups with fewer than 30 samples are omitted so runtime falls back to the next level; exact zero-width rules/direct intervals stay exact and point values never change.'
    ]
  };
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(fixture, null, 2) + '\n');

  const rawMetrics = evaluateSamples(samples, null);
  const fullMetrics = evaluateSamples(samples, fullModel);

  const lodoAcc = metricsAccumulator();
  const lodoGlobalAcc = metricsAccumulator();
  const lodoTargetAcc = fitScales(samples, TARGET_COVERAGE);
  const targetOnlyModel = {
    levels: (lodoTargetAcc.levels || []).filter(level => level.name === 'target')
  };
  // Global target-only ablation still uses LODO folds.
  const lodoTargetAccLodo = metricsAccumulator();
  for (const held of demos) {
    const train = samples.filter(s => s.demo !== held);
    const test = samples.filter(s => s.demo === held);
    const fold = fitScales(train, TARGET_COVERAGE);
    const foldTargetOnly = {
      levels: (fold.levels || []).filter(level => level.name === 'target')
    };
    for (const s of test) {
      const key = `${s.step}|${s.target}`;
      const groups = sampleGroups(s);
      const interval = applyScale(s, scaleFor(fold, s));
      addMetric(lodoAcc, { ...s, low: interval.low, high: interval.high }, key, groups);
      const globalInterval = applyScale(s, scaleFor(foldTargetOnly, s));
      addMetric(lodoTargetAccLodo, {
        ...s,
        low: globalInterval.low,
        high: globalInterval.high
      }, key, groups);
    }
  }
  void lodoGlobalAcc;
  void targetOnlyModel;

  const table = [];
  for (const key of Object.keys(rawMetrics.byGroup).sort()) {
    if (!key.includes('|')) continue;
    const [step, target] = key.split('|');
    table.push({
      step: Number(step),
      target,
      n: rawMetrics.byGroup[key].n,
      raw: rawMetrics.byGroup[key],
      fullFitInSample: fullMetrics.byGroup[key],
      lodo: finalizeMetrics(lodoAcc).byGroup[key],
      lodoTargetOnly: finalizeMetrics(lodoTargetAccLodo).byGroup[key]
    });
  }

  const report = {
    generatedBy: 'scripts/economy-foundation/calibrate_forecast_intervals.mjs',
    version: VERSION,
    fixture: args.out,
    predictionDir: args.predDir,
    policies: args.policies,
    fileCount: files,
    demoCount: demos.length,
    sampleCount: samples.length,
    widthRatioThresholds: WIDTH_THRESHOLDS,
    minSamples: MIN_SAMPLES,
    raw: rawMetrics,
    fullFitInSample: fullMetrics,
    lodo: finalizeMetrics(lodoAcc),
    lodoTargetOnly: finalizeMetrics(lodoTargetAccLodo),
    byStepTarget: table,
    fittedLevels: fullModel.levels.map(level => ({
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
        samples: samples.length,
        demos: demos.length,
        rawOverall: report.raw.overall,
        lodoOverall: report.lodo.overall,
        lodoTargetOnlyOverall: report.lodoTargetOnly.overall,
        fullFitInSampleOverall: report.fullFitInSample.overall,
        fittedLevels: report.fittedLevels
      },
      null,
      2
    )
  );
}

main();
