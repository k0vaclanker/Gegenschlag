#!/usr/bin/env node
// Fit and evaluate the versioned future-round outcome probability model from
// local demo ground truth + causal public observables.
//
// Training uses ground-truth team economy numeric values for feature fitting
// (offline fitting only; runtime forecasters supply causally estimated
// economy/equipment values with the same feature schema). All evaluation
// metrics below use leave-one-demo-out (LODO) folds.
//
// Committed fixture contains aggregate logistic weights/standardization
// constants and bucket economy means only (no player IDs, demo names or raw
// rows). Eval reports stay under gitignored eval/.
//
// Usage:
//   node scripts/economy-foundation/calibrate_future_outcome.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --observables eval/enemy-economy/observables.jsonl \
//     --out fixtures/economy-foundation/future-outcome-2025.12.json \
//     --report-out eval/economy-foundation/future-outcome-report.json

import fs from 'node:fs';
import path from 'node:path';

const VERSION = 'future-outcome-2025.12.1';
const WIN_FEATURES = [
  'side_t',
  'half_start',
  'overtime',
  'score_diff',
  'loss_streak',
  'pre_buy_norm',
  'equip_norm',
  'pre_buy_rel_bucket',
  'equip_rel_bucket'
];
const OBJECTIVE_FEATURES = ['round_norm', 'overtime', 'half_start'];
const BUCKETS = ['pistol', 'early', 'mid', 'late', 'ot'];
const WIN_L2 = 25.0;
const OBJECTIVE_L2 = 5.0;
const MODEL_CLAMP = { minProbability: 0.05, maxProbability: 0.95 };

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    observables: 'eval/enemy-economy/observables.jsonl',
    out: 'fixtures/economy-foundation/future-outcome-2025.12.json',
    reportOut: 'eval/economy-foundation/future-outcome-report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--observables') args.observables = next();
    else if (a === '--out') args.out = next();
    else if (a === '--report-out') args.reportOut = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

const round = (v, digits = 8) => {
  if (v == null || !Number.isFinite(v)) return v;
  const p = 10 ** digits;
  const r = Math.round(v * p) / p;
  return Object.is(r, -0) ? 0 : r;
};

function bucketFor(roundNum, startMoney) {
  if (startMoney === 800 || roundNum === 1 || roundNum === 13) return 'pistol';
  if (roundNum >= 25) return 'ot';
  const offset = ((roundNum - 1) % 12) + 1;
  if (offset <= 3) return 'early';
  if (offset >= 11) return 'late';
  return 'mid';
}

function loadGroundTruth(dir) {
  const index = JSON.parse(fs.readFileSync(path.join(dir, 'index.json'), 'utf8'));
  const truths = new Map();
  for (const demo of index.demos) {
    const gt = JSON.parse(fs.readFileSync(path.join(dir, `${demo.slug}.json`), 'utf8'));
    truths.set(demo.slug, gt);
  }
  return { index, truths };
}

function loadPublicContexts(file) {
  const map = new Map();
  const lines = fs.readFileSync(file, 'utf8').split('\n');
  for (const line of lines) {
    if (!line.trim()) continue;
    const record = JSON.parse(line);
    const key = `${record.demo}|${record.round}`;
    if (!map.has(key)) map.set(key, {});
    map.get(key)[record.enemySide] = record.publicBefore;
  }
  return map;
}

function buildRows(index, truths, publicContexts) {
  const rows = [];
  for (const demo of index.demos) {
    const gt = truths.get(demo.slug);
    for (const r of gt.rounds) {
      const contexts = publicContexts.get(`${demo.slug}|${r.round}`);
      if (!contexts || !contexts.CT || !contexts.T) continue;
      const pb = contexts.CT; // public context fields shared across POVs/sides
      for (const side of ['CT', 'T']) {
        const opp = side === 'T' ? 'CT' : 'T';
        const team = r.teams?.[side]?.totals;
        if (!team) continue;
        const win = r.winner === side;
        const objective = !!(r.defused || r.exploded);
        rows.push({
          demo: demo.slug,
          round: r.round,
          side,
          half_start: !!pb.halfStart,
          overtime: !!pb.overtime,
          start_money: pb.expectedStartMoney ?? null,
          score_diff: (pb.scoreBefore?.[side] ?? 0) - (pb.scoreBefore?.[opp] ?? 0),
          loss_streak: pb.lossStreakBefore?.[side] ?? 0,
          pre: team.preBuyMoney,
          equip: team.equipValue,
          win: win ? 1 : 0,
          objective: objective ? 1 : 0,
          winner_side: r.winner
        });
      }
    }
  }
  return rows;
}

function bucketMeans(rows) {
  const overall = {
    pre: rows.reduce((s, x) => s + x.pre, 0) / Math.max(1, rows.length),
    equip: rows.reduce((s, x) => s + x.equip, 0) / Math.max(1, rows.length)
  };
  const buckets = {};
  for (const b of BUCKETS) {
    const sub = rows.filter(x => bucketFor(x.round, x.start_money) === b);
    if (!sub.length) {
      buckets[b] = { preMean: overall.pre, equipMean: overall.equip, samples: 0 };
    } else {
      buckets[b] = {
        preMean: sub.reduce((s, x) => s + x.pre, 0) / sub.length,
        equipMean: sub.reduce((s, x) => s + x.equip, 0) / sub.length,
        samples: sub.length
      };
    }
  }
  return { buckets, fallback: { preMean: overall.pre, equipMean: overall.equip, samples: rows.length } };
}

function winFeatureValues(x, means) {
  const bucket = bucketFor(x.round, x.start_money);
  const ref = means.buckets[bucket] || means.fallback;
  const values = {
    side_t: x.side === 'T' ? 1 : 0,
    half_start: x.half_start ? 1 : 0,
    overtime: x.overtime ? 1 : 0,
    score_diff: Math.max(-10, Math.min(10, x.score_diff)) / 8,
    loss_streak: Math.max(0, Math.min(4, x.loss_streak)) / 4,
    pre_buy_norm: x.pre / 80000,
    equip_norm: x.equip / 40000,
    pre_buy_rel_bucket: (x.pre - ref.preMean) / 20000,
    equip_rel_bucket: (x.equip - ref.equipMean) / 10000
  };
  return WIN_FEATURES.map(f => values[f]);
}

function objectiveFeatureValues(x, winnerSide, featureNames) {
  const values = {
    round_norm: x.round / 24,
    overtime: x.overtime ? 1 : 0,
    half_start: x.half_start ? 1 : 0
  };
  return featureNames.map(f => values[f]);
}

function solveLinear(A, b) {
  const n = b.length;
  const M = A.map((row, i) => [...row, b[i]]);
  for (let i = 0; i < n; i++) {
    let pivot = i;
    for (let r = i + 1; r < n; r++) {
      if (Math.abs(M[r][i]) > Math.abs(M[pivot][i])) pivot = r;
    }
    if (Math.abs(M[pivot][i]) < 1e-12) throw new Error('singular linear system');
    [M[i], M[pivot]] = [M[pivot], M[i]];
    for (let r = i + 1; r < n; r++) {
      const factor = M[r][i] / M[i][i];
      if (factor === 0) continue;
      for (let c = i; c <= n; c++) M[r][c] -= factor * M[i][c];
    }
  }
  const x = new Array(n).fill(0);
  for (let i = n - 1; i >= 0; i--) {
    let sum = M[i][n];
    for (let c = i + 1; c < n; c++) sum -= M[i][c] * x[c];
    x[i] = sum / M[i][i];
  }
  return x;
}

const sigmoid = z => {
  if (z >= 35) return 1 - 1e-15;
  if (z <= -35) return 1e-15;
  return 1 / (1 + Math.exp(-z));
};

function fitLogistic(X, y, featureNames, l2) {
  const n = X.length;
  const d = featureNames.length;
  if (n === 0) throw new Error('fitLogistic requires samples');
  if (d === 0) {
    const rate = Math.max(1e-4, Math.min(1 - 1e-4, y.reduce((s, v) => s + v, 0) / n));
    return {
      features: [],
      means: [],
      scales: [],
      weights: [],
      intercept: Math.log(rate / (1 - rate))
    };
  }
  const means = new Array(d).fill(0);
  const scales = new Array(d).fill(1);
  for (let j = 0; j < d; j++) {
    let sum = 0;
    for (let i = 0; i < n; i++) sum += X[i][j];
    const mean = sum / n;
    let varSum = 0;
    for (let i = 0; i < n; i++) varSum += (X[i][j] - mean) ** 2;
    const sd = Math.sqrt(varSum / n);
    means[j] = mean;
    scales[j] = sd > 1e-9 ? sd : 1;
  }
  const Z = X.map(row => row.map((v, j) => (v - means[j]) / scales[j]));
  const w = new Array(d).fill(0);
  let b = 0;
  for (let iter = 0; iter < 80; iter++) {
    const g = new Array(d + 1).fill(0);
    const H = Array.from({ length: d + 1 }, () => new Array(d + 1).fill(0));
    for (let i = 0; i < n; i++) {
      let z = b;
      for (let j = 0; j < d; j++) z += w[j] * Z[i][j];
      const p = sigmoid(z);
      const diff = p - y[i];
      const ww = p * (1 - p);
      for (let a = 0; a < d; a++) {
        g[a] += diff * Z[i][a];
        for (let c = 0; c < d; c++) H[a][c] += ww * Z[i][a] * Z[i][c];
      }
      g[d] += diff;
      for (let a = 0; a < d; a++) H[a][d] += ww * Z[i][a];
      H[d][d] += ww;
    }
    for (let a = 0; a < d; a++) {
      g[a] += l2 * w[a];
      H[a][a] += l2;
    }
    for (let a = 0; a <= d; a++) H[a][a] += 1e-9;
    for (let a = 0; a < d; a++) H[d][a] = H[a][d];
    const delta = solveLinear(H, g);
    for (let j = 0; j < d; j++) w[j] -= delta[j];
    b -= delta[d];
    if (Math.max(...delta.map(Math.abs)) < 1e-8) break;
  }
  return {
    features: [...featureNames],
    means: means.map(v => round(v)),
    scales: scales.map(v => round(v)),
    weights: w.map(v => round(v)),
    intercept: round(b)
  };
}

function predictLogistic(model, raw) {
  let logit = model.intercept;
  for (let j = 0; j < model.features.length; j++) {
    const scale = model.scales[j] ?? 1;
    const mean = model.means[j] ?? 0;
    logit += model.weights[j] * ((raw[j] - mean) / scale);
  }
  return sigmoid(logit);
}

function fitOutcomeModel(rows, winFeatures = WIN_FEATURES) {
  const means = bucketMeans(rows);
  const X = rows.map(x => winFeatureValues(x, means));
  const y = rows.map(x => x.win);
  const winModel = fitLogistic(
    X.map(row => winFeatures.map(f => row[WIN_FEATURES.indexOf(f)])),
    y,
    winFeatures,
    WIN_L2
  );
  // Objective models use one deduplicated sample per real round (winner side).
  const seen = new Set();
  const objectiveRows = [];
  for (const x of rows) {
    const key = `${x.demo}|${x.round}`;
    if (seen.has(key)) continue;
    seen.add(key);
    objectiveRows.push(x);
  }
  const objectiveModels = {};
  for (const winnerSide of ['CT', 'T']) {
    const sub = objectiveRows.filter(x => x.winner_side === winnerSide);
    const featureNames = winnerSide === 'CT' ? OBJECTIVE_FEATURES : [];
    const Xo = sub.map(x => objectiveFeatureValues(x, winnerSide, featureNames));
    const yo = sub.map(x => x.objective);
    objectiveModels[winnerSide] = fitLogistic(Xo, yo, featureNames, OBJECTIVE_L2);
  }
  return { winModel, objectiveModels, bucketMeans: means };
}

function predictOutcome(model, x, clamp = MODEL_CLAMP) {
  const means = { buckets: model.bucketMeansMap, fallback: model.fallbackBucket };
  const raw = winFeatureValues(x, means);
  const winRaw = model.winModel.features.map(f => raw[WIN_FEATURES.indexOf(f)]);
  const target_win = Math.max(
    clamp.minProbability,
    Math.min(clamp.maxProbability, predictLogistic(model.winModel, winRaw))
  );
  const objectiveFor = winnerSide => {
    const om = model.objectiveModels[winnerSide];
    const rawObj = objectiveFeatureValues(x, winnerSide, om.features);
    const p = predictLogistic(om, rawObj);
    return Math.max(clamp.minProbability, Math.min(clamp.maxProbability, p));
  };
  const objective_target_win = objectiveFor(x.side);
  const objective_target_loss = objectiveFor(x.side === 'T' ? 'CT' : 'T');
  return {
    target_win,
    objective_given_target_win: objective_target_win,
    objective_given_target_loss: objective_target_loss
  };
}

function attachBucketMaps(model) {
  const bucketMeansMap = {};
  for (const b of BUCKETS) {
    const entry = model.bucketMeans.buckets[b] || model.bucketMeans.fallback;
    bucketMeansMap[b] = entry;
  }
  return { ...model, bucketMeansMap, fallbackBucket: model.bucketMeans.fallback };
}

function metricsFromProbs(rows, fn) {
  let brier4 = 0;
  let logloss4 = 0;
  let winBrier = 0;
  let winLogloss = 0;
  const bins = {};
  for (const x of rows) {
    const p = fn(x);
    const probs = [
      p.target_win * p.objective_given_target_win,
      p.target_win * (1 - p.objective_given_target_win),
      (1 - p.target_win) * p.objective_given_target_loss,
      (1 - p.target_win) * (1 - p.objective_given_target_loss)
    ];
    const actual = [
      x.win && x.objective ? 1 : 0,
      x.win && !x.objective ? 1 : 0,
      !x.win && x.objective ? 1 : 0,
      !x.win && !x.objective ? 1 : 0
    ];
    for (let i = 0; i < 4; i++) brier4 += (probs[i] - actual[i]) ** 2;
    const actualIndex = actual.indexOf(1);
    logloss4 += -Math.log(Math.max(1e-12, probs[actualIndex]));
    winBrier += (p.target_win - x.win) ** 2;
    winLogloss += -(
      x.win * Math.log(Math.max(1e-12, p.target_win)) +
      (1 - x.win) * Math.log(Math.max(1e-12, 1 - p.target_win))
    );
    const bin = Math.min(4, Math.max(0, Math.floor(p.target_win * 5)));
    if (!bins[bin]) bins[bin] = { n: 0, actualWins: 0, predictedWinSum: 0 };
    bins[bin].n += 1;
    bins[bin].actualWins += x.win;
    bins[bin].predictedWinSum += p.target_win;
  }
  const n = rows.length;
  return {
    n,
    winBrier: round(winBrier / n, 5),
    winLogLoss: round(winLogloss / n, 5),
    fourClassBrier: round(brier4 / n, 5),
    fourClassLogLoss: round(logloss4 / n, 5),
    winCalibrationBins: Object.fromEntries(
      Object.entries(bins).map(([k, v]) => [
        `q${k}`,
        {
          n: v.n,
          actualWinRate: round(v.actualWins / v.n, 4),
          predictedWinMean: round(v.predictedWinSum / v.n, 4)
        }
      ])
    )
  };
}

function lodoEvaluate(rows, options) {
  const demos = [...new Set(rows.map(x => x.demo))].sort();
  const predictions = new Map();
  for (const held of demos) {
    const train = rows.filter(x => x.demo !== held);
    const testRows = rows.filter(x => x.demo === held);
    if (options.kind === 'default') {
      for (const x of testRows) {
        predictions.set(`${x.demo}|${x.round}|${x.side}`, {
          target_win: 0.5,
          objective_given_target_win: 0.3,
          objective_given_target_loss: 0.3
        });
      }
      continue;
    }
    if (options.kind === 'side_constant') {
      const winRate = { CT: 0, T: 0 };
      for (const side of ['CT', 'T']) {
        const sub = train.filter(x => x.side === side);
        winRate[side] = sub.length ? sub.reduce((s, x) => s + x.win, 0) / sub.length : 0.5;
      }
      const seen = new Set();
      const objRates = { CT: {}, T: {} };
      for (const x of train) {
        const key = `${x.demo}|${x.round}`;
        if (seen.has(key)) continue;
        seen.add(key);
        const bucket = objRates[x.winner_side];
        bucket.n = (bucket.n || 0) + 1;
        bucket.ok = (bucket.ok || 0) + x.objective;
      }
      for (const side of ['CT', 'T']) {
        const b = objRates[side];
        objRates[side] = b.n ? b.ok / b.n : 0.3;
      }
      for (const x of testRows) {
        predictions.set(`${x.demo}|${x.round}|${x.side}`, {
          target_win: winRate[x.side],
          objective_given_target_win: objRates[x.side],
          objective_given_target_loss: objRates[x.side === 'T' ? 'CT' : 'T']
        });
      }
      continue;
    }
    const features =
      options.kind === 'public_only'
        ? ['side_t', 'half_start', 'overtime', 'score_diff', 'loss_streak']
        : options.features || WIN_FEATURES;
    const fitted = attachBucketMaps(fitOutcomeModel(train, features));
    for (const x of testRows) {
      predictions.set(`${x.demo}|${x.round}|${x.side}`, predictOutcome(fitted, x));
    }
  }
  return metricsFromProbs(rows, x => predictions.get(`${x.demo}|${x.round}|${x.side}`));
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log(
      'Usage: node scripts/economy-foundation/calibrate_future_outcome.mjs [--ground-truth-dir dir] [--observables file] [--out fixture.json] [--report-out report.json]'
    );
    process.exit(0);
  }
  const { index, truths } = loadGroundTruth(args.gtDir);
  const publicContexts = loadPublicContexts(args.observables);
  const rows = buildRows(index, truths, publicContexts);
  if (!rows.length) throw new Error('no outcome training rows found');

  const full = fitOutcomeModel(rows, WIN_FEATURES);
  const fixture = {
    version: VERSION,
    notes: [
      'Aggregate logistic future-round outcome model fitted offline from 12 local CS2 demos (249 rounds / 498 team-rounds); no player identifiers, demo names or raw rows.',
      'winModel predicts target-team round win probability from causal public context (side, half/OT, score differential, loss streak) plus target pre-buy/equipment relative to round-bucket means; objectiveModels predict P(bomb objective | winner side) from winner-side public context.',
      'Fitted with L2-regularized Newton logistic regression (win lambda=25, objective lambda=5); runtime economy features are causal estimator values, not ground truth.'
    ],
    winModel: full.winModel,
    objectiveModels: full.objectiveModels,
    bucketEconomy: Object.fromEntries(
      BUCKETS.map(b => [
        b,
        {
          preMean: round(full.bucketMeans.buckets[b].preMean, 4),
          equipMean: round(full.bucketMeans.buckets[b].equipMean, 4),
          samples: full.bucketMeans.buckets[b].samples
        }
      ])
    ),
    fallbackBucketEconomy: {
      preMean: round(full.bucketMeans.fallback.preMean, 4),
      equipMean: round(full.bucketMeans.fallback.equipMean, 4),
      samples: full.bucketMeans.fallback.samples
    },
    minProbability: MODEL_CLAMP.minProbability,
    maxProbability: MODEL_CLAMP.maxProbability
  };
  const fixtureModel = attachBucketMaps({
    winModel: full.winModel,
    objectiveModels: full.objectiveModels,
    bucketMeans: full.bucketMeans
  });

  const report = {
    generatedBy: 'scripts/economy-foundation/calibrate_future_outcome.mjs',
    version: VERSION,
    fixture: args.out,
    sampleCount: rows.length,
    demoCount: new Set(rows.map(x => x.demo)).size,
    winFeatures: WIN_FEATURES,
    objectiveFeatures: OBJECTIVE_FEATURES,
    fitted: {
      winModel: full.winModel,
      objectiveModels: full.objectiveModels,
      bucketEconomy: fixture.bucketEconomy,
      fallbackBucketEconomy: fixture.fallbackBucketEconomy
    },
    fullFitInSample: metricsFromProbs(rows, x => predictOutcome(fixtureModel, x)),
    lodo: {
      default_0_5_0_3: lodoEvaluate(rows, { kind: 'default' }),
      sideConstant: lodoEvaluate(rows, { kind: 'side_constant' }),
      publicOnlyLogistic: lodoEvaluate(rows, { kind: 'public_only' }),
      calibratedTargetEconomy: lodoEvaluate(rows, { kind: 'features', features: WIN_FEATURES })
    },
    perDemo: {}
  };
  // Per-demo LODO metrics for the committed model.
  const demos = [...new Set(rows.map(x => x.demo))].sort();
  for (const held of demos) {
    const train = rows.filter(x => x.demo !== held);
    const testRows = rows.filter(x => x.demo === held);
    const fold = attachBucketMaps(fitOutcomeModel(train, WIN_FEATURES));
    const demoPred = metricsFromProbs(testRows, x => predictOutcome(fold, x));
    report.perDemo[held] = {
      n: demoPred.n,
      winBrier: demoPred.winBrier,
      winLogLoss: demoPred.winLogLoss,
      fourClassBrier: demoPred.fourClassBrier,
      fourClassLogLoss: demoPred.fourClassLogLoss
    };
  }

  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(fixture, null, 2) + '\n');
  fs.mkdirSync(path.dirname(path.resolve(args.reportOut)), { recursive: true });
  fs.writeFileSync(args.reportOut, JSON.stringify(report, null, 2) + '\n');
  console.log(
    JSON.stringify(
      {
        fixture: args.out,
        report: args.reportOut,
        samples: rows.length,
        lodo: report.lodo,
        fullFitInSample: report.fullFitInSample
      },
      null,
      2
    )
  );
}

main();
