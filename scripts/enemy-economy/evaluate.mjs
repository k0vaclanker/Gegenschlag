#!/usr/bin/env node
// Compare enemy-economy predictions (JSONL) against demo ground truth and emit
// a metrics report (MAE/RMSE/bias/interval coverage/buy-tag accuracy/Brier/F1,
// broken down by actual buy, round bucket, side, demo and evidence regime).
//
// Prediction record schema (JSONL):
// {
//   "demo": "<slug (file basename without .dem) or filename>",
//   "round": 5, "side": "T", "phase": "freeze_end",
//   "targets": {
//     "team_pre_buy_money": {"point": 4000, "low": 2000, "high": 7000, "confidence": 0.4},
//     "team_post_buy_money": {...},
//     "team_spent": {...},
//     "team_equip_value": {...},
//     "team_next_pre_buy_money": {...},
//     "team_buy_tag": {"point": "full", "distribution": {"full":0.6,"half":0.2,"force":0.1,"eco":0.1}},
//     "players": {"<steamid>": {"post_buy_money": {"point": 800}, "pre_buy_money": ..., "equip_value": ..., "buy_tag": "full"}}
//   },
//   "evidence": ["public","killfeed"]
// }

import fs from 'node:fs';
import path from 'node:path';

const BUY_CLASSES = ['full', 'half', 'force', 'eco'];
const NUMERIC_THRESHOLDS = [250, 500, 1000, 2000];

function parseArgs(argv) {
  const args = { gtDir: null, predictions: null, out: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions') args.predictions = next();
    else if (a === '--out') args.out = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

function normalizeTag(value) {
  if (value == null) return null;
  const s = String(value).trim().toLowerCase();
  if (s === 'gun' || s === 'half_buy' || s === 'halfbuy' || s === 'gunround') return 'half';
  if (s === 'full_buy' || s === 'fullbuy') return 'full';
  if (s === 'force_buy' || s === 'forcebuy') return 'force';
  if (s === 'eco_save' || s === 'save' || s === 'eco') return 'eco';
  if (s === 'pistol') return 'eco';
  return null;
}

function statsValues(values) {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const n = values.length;
  const sum = values.reduce((s, v) => s + v, 0);
  return {
    n,
    mean: sum / n,
    median: n % 2 ? sorted[(n - 1) / 2] : (sorted[n / 2 - 1] + sorted[n / 2]) / 2,
    min: sorted[0],
    max: sorted[n - 1]
  };
}

function roundPercent(v) {
  return v == null ? null : Number(v.toFixed(4));
}

class NumericAcc {
  constructor(name) {
    this.name = name;
    this.n = 0;
    this.pointMissing = 0;
    this.intervals = 0;
    this.covered = 0;
    this.widthSum = 0;
    this.absSum = 0;
    this.sqSum = 0;
    this.errSum = 0;
    this.errors = [];
    this.within = Object.fromEntries(NUMERIC_THRESHOLDS.map(t => [t, 0]));
    this.byActualTag = {};
    this.byBucket = {};
    this.bySide = {};
    this.byDemo = {};
    this.byEvidence = {};
    this.invalidIntervals = 0;
  }
  add(truth, pred, groups) {
    if (truth == null) return;
    this.n += 1;
    const point = pred && Number.isFinite(pred.point) ? pred.point : pred && Number.isFinite(pred) ? pred : null;
    const low = pred && Number.isFinite(pred.low) ? pred.low : null;
    const high = pred && Number.isFinite(pred.high) ? pred.high : null;
    const hasInterval = low != null && high != null;
    if (hasInterval) {
      this.intervals += 1;
      if (low > high) this.invalidIntervals += 1;
      else {
        this.widthSum += high - low;
        if (truth >= low && truth <= high) this.covered += 1;
      }
    }
    if (point == null) {
      this.pointMissing += 1;
      return;
    }
    const err = point - truth;
    const abs = Math.abs(err);
    this.absSum += abs;
    this.sqSum += err * err;
    this.errSum += err;
    if (this.errors.length < 5000) this.errors.push(abs);
    for (const t of NUMERIC_THRESHOLDS) if (abs <= t) this.within[t] += 1;
    for (const [groupKey, groupVal] of Object.entries(groups)) {
      const map = this[groupKey];
      if (!map) continue;
      const acc = (map[groupVal] ||= { n: 0, absSum: 0, sqSum: 0, covered: 0, intervals: 0, widthSum: 0 });
      acc.n += 1;
      acc.absSum += abs;
      acc.sqSum += err * err;
      if (hasInterval && low <= high) {
        acc.intervals += 1;
        acc.widthSum += high - low;
        if (truth >= low && truth <= high) acc.covered += 1;
      }
    }
  }
  summarize() {
    if (this.n === 0) return { n: 0, pointMissing: this.pointMissing };
    const pointed = this.n - this.pointMissing;
    const out = {
      n: this.n,
      pointMissing: this.pointMissing,
      mae: pointed ? roundPercent(this.absSum / pointed) : null,
      rmse: pointed ? roundPercent(Math.sqrt(this.sqSum / pointed)) : null,
      bias: pointed ? roundPercent(this.errSum / pointed) : null,
      medianAbsError: pointed ? roundPercent(statsValues(this.errors).median) : null,
      within: pointed
        ? Object.fromEntries(NUMERIC_THRESHOLDS.map(t => [`${t}`, roundPercent(this.within[t] / pointed)]))
        : {},
      intervals: this.intervals,
      intervalCoverage: this.intervals ? roundPercent(this.covered / this.intervals) : null,
      meanIntervalWidth: this.intervals ? roundPercent(this.widthSum / this.intervals) : null,
      intervalInvalid: this.invalidIntervals
    };
    const groupOut = (map) =>
      Object.fromEntries(
        Object.entries(map).map(([k, v]) => [
          k,
          {
            n: v.n,
            mae: roundPercent(v.absSum / v.n),
            rmse: roundPercent(Math.sqrt(v.sqSum / v.n)),
            intervalCoverage: v.intervals ? roundPercent(v.covered / v.intervals) : null,
            meanIntervalWidth: v.intervals ? roundPercent(v.widthSum / v.intervals) : null
          }
        ])
      );
    out.byActualTag = groupOut(this.byActualTag);
    out.byBucket = groupOut(this.byBucket);
    out.bySide = groupOut(this.bySide);
    out.byDemo = groupOut(this.byDemo);
    out.byEvidence = groupOut(this.byEvidence);
    return out;
  }
}

class TagAcc {
  constructor() {
    this.n = 0;
    this.missing = 0;
    this.correct = 0;
    this.brierSum = 0;
    this.loglossSum = 0;
    this.distCount = 0;
    this.confusion = {};
    this.classCounts = Object.fromEntries(BUY_CLASSES.map(c => [c, { n: 0, correct: 0, pred: 0, tp: 0 }]));
    this.byActualTag = {};
    this.byBucket = {};
    this.bySide = {};
    this.byDemo = {};
    this.byEvidence = {};
  }
  addTruth(truthTag, pred, groups) {
    if (!truthTag) return;
    this.n += 1;
    const p = pred && typeof pred === 'object' ? pred : { point: pred };
    const dist = p.distribution && typeof p.distribution === 'object' ? p.distribution : null;
    let point = normalizeTag(p.point ?? p.tag ?? (dist ? null : p));
    if (!point && dist) {
      let best = null;
      let bestVal = -Infinity;
      for (const c of BUY_CLASSES) {
        const v = Number(dist[c] ?? dist[c === 'half' ? 'gun' : c] ?? 0);
        if (Number.isFinite(v) && v > bestVal) {
          bestVal = v;
          best = c;
        }
      }
      point = best;
    }
    if (!point) {
      this.missing += 1;
      return;
    }
    const correct = point === truthTag;
    if (correct) this.correct += 1;
    const confRow = (this.confusion[truthTag] ||= {});
    confRow[point] = (confRow[point] || 0) + 1;
    if (!this.classCounts[truthTag]) this.classCounts[truthTag] = { n: 0, correct: 0, pred: 0, tp: 0 };
    if (!this.classCounts[point]) this.classCounts[point] = { n: 0, correct: 0, pred: 0, tp: 0 };
    this.classCounts[truthTag].n += 1;
    if (correct) this.classCounts[truthTag].correct += 1;
    this.classCounts[point].pred += 1;
    if (correct) this.classCounts[point].tp += 1;
    if (dist) {
      const raw = BUY_CLASSES.map(c => Math.max(0, Number(dist[c] ?? dist[c === 'half' ? 'gun' : c] ?? 0)));
      const sum = raw.reduce((s, v) => s + v, 0);
      if (sum > 0) {
        const probs = raw.map(v => v / sum);
        this.distCount += 1;
        let brier = 0;
        let logloss = 0;
        BUY_CLASSES.forEach((c, idx) => {
          const y = c === truthTag ? 1 : 0;
          brier += (probs[idx] - y) ** 2;
          if (y === 1) logloss -= Math.log(Math.max(1e-12, probs[idx]));
        });
        this.brierSum += brier;
        this.loglossSum += logloss;
      }
    }
    for (const [groupKey, groupVal] of Object.entries(groups)) {
      const map = this[groupKey];
      if (!map) continue;
      const acc = (map[groupVal] ||= { n: 0, correct: 0 });
      acc.n += 1;
      if (correct) acc.correct += 1;
    }
  }
  summarize() {
    const out = {
      n: this.n,
      missing: this.missing,
      accuracy: this.n ? roundPercent(this.correct / this.n) : null,
      distributionCount: this.distCount,
      brierScore: this.distCount ? roundPercent(this.brierSum / this.distCount) : null,
      logLoss: this.distCount ? roundPercent(this.loglossSum / this.distCount) : null,
      confusion: this.confusion
    };
    out.perClass = {};
    for (const c of Object.keys(this.classCounts)) {
      const cc = this.classCounts[c];
      const precision = cc.pred ? cc.tp / cc.pred : 0;
      const recall = cc.n ? cc.correct / cc.n : 0;
      const f1 = precision + recall ? (2 * precision * recall) / (precision + recall) : 0;
      out.perClass[c] = {
        n: cc.n,
        precision: roundPercent(precision),
        recall: roundPercent(recall),
        f1: roundPercent(f1)
      };
    }
    const f1s = Object.values(out.perClass).filter(v => v.n > 0).map(v => v.f1 ?? 0);
    out.macroF1 = f1s.length ? roundPercent(f1s.reduce((s, v) => s + v, 0) / f1s.length) : null;
    const groupOut = (map) =>
      Object.fromEntries(
        Object.entries(map).map(([k, v]) => [k, { n: v.n, accuracy: v.n ? roundPercent(v.correct / v.n) : null }])
      );
    out.byActualTag = groupOut(this.byActualTag);
    out.byBucket = groupOut(this.byBucket);
    out.bySide = groupOut(this.bySide);
    out.byDemo = groupOut(this.byDemo);
    out.byEvidence = groupOut(this.byEvidence);
    return out;
  }
}

function bucketFor(round) {
  if (round.halfStart && round.expectedStartMoney === 800) return 'pistol';
  if (round.overtime) return 'ot';
  if (round.round <= 3) return 'early';
  if (round.round <= 9) return 'mid';
  if (round.round <= 12) return 'late';
  if (round.round <= 15) return 'second_pistol';
  if (round.round <= 21) return 'second_mid';
  if (round.round <= 24) return 'second_late';
  return 'other';
}

function truthTargets(round, side) {
  const team = round.teams[side];
  if (!team) return null;
  const players = Object.values(team.players);
  const nextVals = players.map(p => p.nextPreBuyMoney);
  const nextTeamPreBuy = nextVals.every(v => v != null) ? nextVals.reduce((s, v) => s + v, 0) : null;
  return {
    numeric: {
      team_pre_buy_money: team.totals.preBuyMoney,
      team_post_buy_money: team.totals.postBuyMoney,
      team_spent: team.totals.spent,
      team_equip_value: team.totals.equipValue,
      team_avg_pre_buy_money: team.totals.avgPreBuyMoney,
      team_avg_post_buy_money: team.totals.avgPostBuyMoney,
      team_avg_equip_value: team.totals.avgEquipValue,
      team_next_pre_buy_money: nextTeamPreBuy
    },
    tag: team.structureTag,
    players: team.players,
    structureTag: team.structureTag,
    demoLabAvgEquipTag: team.demoLabAvgEquipTag
  };
}

const PLAYER_NUMERIC = {
  pre_buy_money: 'preBuyMoney',
  post_buy_money: 'postBuyMoney',
  spent: 'spent',
  equip_value: 'equipValue'
};

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/enemy-economy/evaluate.mjs --ground-truth-dir <dir> --predictions <pred.jsonl> [--out report.json]');
    process.exit(0);
  }
  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', '..');
  const gtDir = args.gtDir || path.join(repoRoot, 'eval', 'enemy-economy', 'ground-truth');
  if (!args.predictions) throw new Error('--predictions is required');
  const index = JSON.parse(fs.readFileSync(path.join(gtDir, 'index.json'), 'utf8'));
  const truth = new Map();
  for (const d of index.demos) {
    const gt = JSON.parse(fs.readFileSync(path.join(gtDir, `${d.slug}.json`), 'utf8'));
    for (const round of gt.rounds) {
      for (const side of ['CT', 'T']) {
        truth.set(`${d.slug}|${round.round}|${side}`, { gt, round, side });
      }
    }
  }
  const gtTeamRounds = truth.size;

  const numericAccs = {};
  for (const name of [
    'team_pre_buy_money',
    'team_post_buy_money',
    'team_spent',
    'team_equip_value',
    'team_avg_pre_buy_money',
    'team_avg_post_buy_money',
    'team_avg_equip_value',
    'team_next_pre_buy_money',
    ...Object.keys(PLAYER_NUMERIC).map(k => `player_${k}`)
  ]) {
    numericAccs[name] = new NumericAcc(name);
  }
  const tagAcc = new TagAcc();
  const playerTagAcc = new TagAcc();

  const targetPresence = {};
  let predictionLines = 0;
  let unmatched = 0;
  let duplicateKeys = 0;
  const seen = new Set();
  const predictionKeys = new Set();

  const lines = fs
    .readFileSync(args.predictions, 'utf8')
    .split('\n')
    .map(l => l.trim())
    .filter(Boolean);
  for (const line of lines) {
    predictionLines += 1;
    let pred;
    try {
      pred = JSON.parse(line);
    } catch (err) {
      unmatched += 1;
      continue;
    }
    const demoKey = String(pred.demo || '').replace(/\.dem$/i, '');
    const roundNum = Number(pred.round);
    const side = String(pred.side || '').toUpperCase();
    const key = `${demoKey}|${roundNum}|${side}`;
    predictionKeys.add(key);
    if (seen.has(key)) duplicateKeys += 1;
    seen.add(key);
    const entry = truth.get(key);
    if (!entry) {
      unmatched += 1;
      continue;
    }
    const targets = pred.targets || pred;
    const t = truthTargets(entry.round, side);
    const groups = {
      byActualTag: t.structureTag,
      byBucket: bucketFor(entry.round),
      bySide: side,
      byDemo: demoKey,
      byEvidence: Array.isArray(pred.evidence) && pred.evidence.length ? [...pred.evidence].sort().join('+') : 'unspecified'
    };
    for (const [targetName, truthVal] of Object.entries(t.numeric)) {
      if (targets && Object.prototype.hasOwnProperty.call(targets, targetName)) {
        targetPresence[targetName] = (targetPresence[targetName] || 0) + 1;
        numericAccs[targetName].add(truthVal, targets[targetName], groups);
      }
    }
    if (targets && Object.prototype.hasOwnProperty.call(targets, 'team_buy_tag')) {
      tagAcc.addTruth(t.structureTag, targets.team_buy_tag, groups);
    }
    if (targets && targets.players && typeof targets.players === 'object') {
      for (const [playerKey, playerPred] of Object.entries(targets.players)) {
        let playerTruth = t.players[playerKey];
        if (!playerTruth) {
          playerTruth = Object.values(t.players).find(p => p.name === playerKey || p.steamid === playerKey);
        }
        if (!playerTruth) continue;
        for (const [targetName, field] of Object.entries(PLAYER_NUMERIC)) {
          if (Object.prototype.hasOwnProperty.call(playerPred, targetName)) {
            targetPresence[`players.${targetName}`] = (targetPresence[`players.${targetName}`] || 0) + 1;
            numericAccs[`player_${targetName}`].add(playerTruth[field], playerPred[targetName], groups);
          }
        }
        if (Object.prototype.hasOwnProperty.call(playerPred, 'buy_tag')) {
          playerTagAcc.addTruth(playerTruth.actualTag, playerPred.buy_tag, groups);
        }
      }
    }
  }

  // Coverage/missing for numeric targets: count how many team-rounds got a
  // point/interval per target by scanning predictions again is costly; report
  // n as grounded predictions seen (truth non-null) and missing vs gtTeamRounds.
  const numericSummary = {};
  for (const [name, acc] of Object.entries(numericAccs)) {
    const summary = acc.summarize();
    if (summary.n > 0) {
      const baseTarget = name.replace(/^player_/, '');
      const presence = name.startsWith('player_')
        ? targetPresence[`players.${baseTarget}`] || 0
        : targetPresence[name] || 0;
      summary.presentTeamRounds = presence;
      summary.missingTeamRounds = gtTeamRounds - presence;
      numericSummary[name] = summary;
    }
  }
  const report = {
    groundTruthDir: gtDir,
    predictionsFile: args.predictions,
    groundTruthTeamRounds: gtTeamRounds,
    predictionLines,
    matchedPredictionKeys: predictionKeys.size - unmatched,
    unmatchedPredictions: unmatched,
    duplicateKeys,
    numeric: numericSummary,
    buyTag: tagAcc.n || tagAcc.missing ? tagAcc.summarize() : null,
    playerBuyTag: playerTagAcc.n || playerTagAcc.missing ? playerTagAcc.summarize() : null
  };
  if (args.out) {
    fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
    fs.writeFileSync(args.out, JSON.stringify(report, null, 2) + '\n');
  }
  console.log(
    JSON.stringify(
      {
        groundTruthTeamRounds: report.groundTruthTeamRounds,
        predictions: report.predictionLines,
        matched: report.matchedPredictionKeys,
        unmatched: report.unmatchedPredictions,
        numeric: Object.fromEntries(
          Object.entries(report.numeric).map(([k, v]) => [
            k,
            {
              n: v.n,
              mae: v.mae,
              rmse: v.rmse,
              bias: v.bias,
              intervalCoverage: v.intervalCoverage,
              meanIntervalWidth: v.meanIntervalWidth,
              within: v.within
            }
          ])
        ),
        buyTag: report.buyTag
          ? {
              n: report.buyTag.n,
              accuracy: report.buyTag.accuracy,
              macroF1: report.buyTag.macroF1,
              brierScore: report.buyTag.brierScore,
              logLoss: report.buyTag.logLoss
            }
          : null,
        playerBuyTag: report.playerBuyTag
          ? { n: report.playerBuyTag.n, accuracy: report.playerBuyTag.accuracy, macroF1: report.playerBuyTag.macroF1 }
          : null
      },
      null,
      2
    )
  );
}

main();
