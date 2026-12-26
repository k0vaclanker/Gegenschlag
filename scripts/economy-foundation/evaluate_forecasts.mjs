#!/usr/bin/env node
// Summarize multi-horizon forecast prediction trees emitted by
// economy-foundation-eval: point/interval metrics per horizon/mode/arm/role/
// policy/target plus future-outcome probability Brier/log-loss/calibration.
//
// Usage:
//   node scripts/economy-foundation/evaluate_forecasts.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --predictions-dir eval/economy-foundation/iter3_final_predictions \
//     --out eval/economy-foundation/iter3_forecast_report.json

import fs from 'node:fs';
import path from 'node:path';

const DEFAULT_TARGETS = [
  ['pre', 'team_pre_buy_money'],
  ['post', 'team_post_buy_money'],
  ['spent', 'team_spent'],
  ['equip', 'team_equip_value']
];

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    predDir: 'eval/economy-foundation/iter3_final_predictions',
    policies: null,
    modes: null,
    targets: DEFAULT_TARGETS,
    out: 'eval/economy-foundation/forecast_report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions-dir') args.predDir = next();
    else if (a === '--policies') args.policies = next().split(',').filter(Boolean);
    else if (a === '--modes') args.modes = next().split(',').filter(Boolean);
    else if (a === '--out') args.out = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

const r4 = v => (v == null || !Number.isFinite(v) ? null : Number(v.toFixed(4)));
const r2 = v => (v == null || !Number.isFinite(v) ? null : Number(v.toFixed(2)));

function loadTruth(dir) {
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
          win: r.winner === side ? 1 : 0,
          objective: r.defused || r.exploded ? 1 : 0,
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

function newNumeric() {
  return { n: 0, maeSum: 0, biasSum: 0, sqSum: 0, covered: 0, intervals: 0, widthSum: 0 };
}
function addNumeric(acc, truth, pred) {
  if (truth == null || !pred || !Number.isFinite(pred.point)) return;
  acc.n += 1;
  const err = pred.point - truth;
  acc.maeSum += Math.abs(err);
  acc.biasSum += err;
  acc.sqSum += err * err;
  if (Number.isFinite(pred.low) && Number.isFinite(pred.high) && pred.low <= pred.high) {
    acc.intervals += 1;
    acc.widthSum += pred.high - pred.low;
    if (truth >= pred.low && truth <= pred.high) acc.covered += 1;
  }
}
function summarizeNumeric(a) {
  return {
    n: a.n,
    mae: a.n ? r2(a.maeSum / a.n) : null,
    bias: a.n ? r2(a.biasSum / a.n) : null,
    rmse: a.n ? r2(Math.sqrt(a.sqSum / a.n)) : null,
    intervalCoverage: a.intervals ? r4(a.covered / a.intervals) : null,
    meanIntervalWidth: a.intervals ? r2(a.widthSum / a.intervals) : null,
    intervals: a.intervals
  };
}

function newOutcome() {
  return {
    n: 0,
    winBrierSum: 0,
    winLoglossSum: 0,
    objectiveBrierSum: 0,
    objectiveLoglossSum: 0,
    fourClassBrierSum: 0,
    fourClassLoglossSum: 0,
    bins: {}
  };
}
function addOutcome(acc, truth, probs) {
  if (!probs) return;
  const pw = probs.targetWin;
  const po = probs.objective;
  if (!Number.isFinite(pw) || !Number.isFinite(po)) return;
  const q = [
    probs.targetWinObjective,
    probs.targetWinElimination,
    probs.targetLossObjective,
    probs.targetLossElimination
  ].map(v => Math.max(0, Math.min(1, Number(v) || 0)));
  const qsum = q.reduce((s, v) => s + v, 0);
  const probs4 = qsum > 0 ? q.map(v => v / qsum) : [0.25, 0.25, 0.25, 0.25];
  const actual4 = [
    truth.win && truth.objective ? 1 : 0,
    truth.win && !truth.objective ? 1 : 0,
    !truth.win && truth.objective ? 1 : 0,
    !truth.win && !truth.objective ? 1 : 0
  ];
  acc.n += 1;
  acc.winBrierSum += (pw - truth.win) ** 2;
  acc.winLoglossSum += -(
    truth.win * Math.log(Math.max(1e-9, pw)) +
    (1 - truth.win) * Math.log(Math.max(1e-9, 1 - pw))
  );
  acc.objectiveBrierSum += (po - truth.objective) ** 2;
  acc.objectiveLoglossSum += -(
    truth.objective * Math.log(Math.max(1e-9, po)) +
    (1 - truth.objective) * Math.log(Math.max(1e-9, 1 - po))
  );
  for (let i = 0; i < 4; i++) {
    acc.fourClassBrierSum += (probs4[i] - actual4[i]) ** 2;
    if (actual4[i] === 1) acc.fourClassLoglossSum += -Math.log(Math.max(1e-9, probs4[i]));
  }
  const bin = Math.min(4, Math.max(0, Math.floor(pw * 5)));
  const b = (acc.bins[bin] ||= { n: 0, actualWins: 0, predictedWinSum: 0 });
  b.n += 1;
  b.actualWins += truth.win;
  b.predictedWinSum += pw;
}
function summarizeOutcome(a) {
  if (!a.n) return null;
  return {
    n: a.n,
    winBrier: r4(a.winBrierSum / a.n),
    winLogLoss: r4(a.winLoglossSum / a.n),
    objectiveBrier: r4(a.objectiveBrierSum / a.n),
    objectiveLogLoss: r4(a.objectiveLoglossSum / a.n),
    fourClassBrier: r4(a.fourClassBrierSum / a.n),
    fourClassLogLoss: r4(a.fourClassLoglossSum / a.n),
    winCalibrationBins: Object.fromEntries(
      Object.entries(a.bins)
        .sort(([x], [y]) => Number(x) - Number(y))
        .map(([k, v]) => [
          `q${k}`,
          {
            n: v.n,
            actualWinRate: r4(v.actualWins / v.n),
            predictedWinMean: r4(v.predictedWinSum / v.n)
          }
        ])
    )
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: node scripts/economy-foundation/evaluate_forecasts.mjs [--ground-truth-dir dir] [--predictions-dir dir] [--policies a,b] [--modes public,killfeed] [--out report.json]'
    );
    process.exit(0);
  }
  const truth = loadTruth(args.gtDir);
  const groups = new Map();
  const ensure = key => {
    if (!groups.has(key)) {
      groups.set(key, {
        numeric: Object.fromEntries(args.targets.map(([target]) => [target, newNumeric()])),
        outcome: newOutcome()
      });
    }
    return groups.get(key);
  };
  const forecastRoot = path.join(args.predDir, 'forecast');
  const policies = args.policies || (fs.existsSync(forecastRoot) ? fs.readdirSync(forecastRoot).sort() : []);
  for (const policy of policies) {
    const policyDir = path.join(forecastRoot, policy);
    if (!fs.existsSync(policyDir)) continue;
    const horizons = fs.readdirSync(policyDir).filter(d => /^h\d+$/.test(d)).sort();
    for (const hd of horizons) {
      const horizon = Number(hd.slice(1));
      const hDir = path.join(policyDir, hd);
      for (const mode of fs.readdirSync(hDir).sort()) {
        if (args.modes && !args.modes.includes(mode)) continue;
        const modeDir = path.join(hDir, mode);
        if (!fs.statSync(modeDir).isDirectory()) continue;
        for (const file of fs.readdirSync(modeDir).sort()) {
          if (!file.endsWith('.jsonl')) continue;
          const role = file.endsWith('_own.jsonl') ? 'own' : 'enemy';
          const arm = file.replace(/\.jsonl$/, '').replace(/_own$/, '');
          for (const line of fs.readFileSync(path.join(modeDir, file), 'utf8').split('\n')) {
            if (!line.trim()) continue;
            const record = JSON.parse(line);
            const row = truth.get(`${record.demo}|${record.round}|${record.side}`);
            if (!row) continue;
            const keys = [
              `${policy}|h${horizon}|${mode}|${arm}|${role}|all`,
              `${policy}|h${horizon}|${mode}|${arm}|${role}|target`
            ];
            let targetGroup = null;
            for (const key of keys) {
              const g = ensure(key);
              for (const [target, targetKey] of args.targets) {
                addNumeric(g.numeric[target], row[target], record.targets?.[targetKey]);
              }
              if (!targetGroup) targetGroup = g;
            }
            const outcomeRound = record.forecastOutcomeProbabilities?.outcomeRound ?? record.round - 1;
            if (horizon >= 2 && record.forecastOutcomeProbabilities) {
              const orow = truth.get(`${record.demo}|${outcomeRound}|${record.side}`);
              if (orow) {
                for (const key of keys) addOutcome(ensure(key).outcome, orow, record.forecastOutcomeProbabilities);
              }
            }
            void targetGroup;
          }
        }
      }
    }
  }
  const rows = [];
  for (const [key, value] of [...groups.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (key.endsWith('|target')) continue;
    const [policy, horizon, mode, arm, role] = key.split('|');
    rows.push({
      policy,
      horizon: Number(horizon.slice(1)),
      mode,
      arm,
      role: role === 'all' ? 'all' : role,
      numeric: Object.fromEntries(
        Object.entries(value.numeric).map(([target, acc]) => [target, summarizeNumeric(acc)])
      ),
      outcome: summarizeOutcome(value.outcome)
    });
  }
  const report = { generatedBy: 'scripts/economy-foundation/evaluate_forecasts.mjs', predictionDir: args.predDir, rowCount: rows.length, rows };
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(report, null, 2) + '\n');
  console.log(JSON.stringify({ out: args.out, rows: rows.length }, null, 2));
}

main();
