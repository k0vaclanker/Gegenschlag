#!/usr/bin/env node
// Fit the versioned enemy-economy behavior calibration from offline demo
// ground truth (aggregate statistics/weights/trees only; no identifiers or
// raw demo rows are emitted).
//
// Usage:
//   node scripts/enemy-economy/calibrate_enemy_economy.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --out fixtures/enemy-economy/behavior-2025.12.json
//
//   # Leave-one-demo-out fold models + full model for held-out evaluation:
//   node scripts/enemy-economy/calibrate_enemy_economy.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --lodo-dir eval/enemy-economy/calibration
//
// The feature orderings and model shapes here must match
// `crates/gegenschlag-core/src/enemy_economy/estimator.rs` and `behavior.rs`.

import fs from 'node:fs';
import path from 'node:path';

const TAG_CLASSES = ['full', 'half', 'force', 'eco'];
const TAG_THRESHOLDS = [3500, 2000, 1000];
const RESIDUAL_PROBS = [0.01, 0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6, 0.65, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95, 0.99];

const POLICY_FEATURES = [
  'side_t', 'is_pistol', 'is_early', 'is_late', 'is_ot', 'pre_sum', 'alive_prev',
  'prev_equip_sum', 'prev_n35', 'loss_streak', 'score_diff', 'round'
];
const TAG_FEATURES = [
  'side_t', 'is_pistol', 'is_early', 'is_late', 'is_ot', 'pre_sum', 'post_sum',
  'spent_sum', 'eq_mean', 'eq_min', 'eq_max', 'n35', 'n25', 'n20', 'n15', 'n10',
  'votes_full', 'votes_half', 'votes_force', 'votes_eco', 'alive_prev', 'prev_equip_sum'
];
const SPEND_FEATURES = [
  'bias', 'side_t', 'alive_prev', 'prev_equip_k_alive', 'pre_k', 'pre_over_5200_k',
  'pistol', 'early', 'late', 'ot', 'tag_half', 'tag_half_alive', 'tag_force',
  'tag_force_alive', 'tag_eco', 'tag_eco_alive'
];
const EQUIP_FEATURES = [
  'bias', 'side_t', 'alive_prev', 'prev_equip_k_alive', 'spent_k', 'pistol', 'early',
  'late', 'ot', 'alive_spent_k', 'alive_prev_equip_k', 'tag_half', 'tag_force', 'tag_eco'
];

const KILL_AWARDS = {
  glock: 300, usp_silencer: 300, usp: 300, elite: 300, p250: 300, tec9: 300,
  fiveseven: 300, cz75a: 300, deagle: 300, revolver: 300,
  mp9: 600, mac10: 600, mp7: 600, mp5sd: 600, ump45: 600, bizon: 600,
  p90: 300,
  ak47: 300, m4a1_silencer: 300, m4a1: 300, galilar: 300, famas: 300, ssg08: 300,
  sg556: 300, aug: 300, scar20: 300, g3sg1: 300, negev: 300, m249: 300,
  nova: 900, mag7: 900, sawedoff: 900, xm1014: 300,
  awp: 100, zeus: 100, taser: 100, zeusx27: 100,
  knife: 1500, knife_t: 1500, knife_ct: 1500,
  hegrenade: 300, inferno: 300, molotov: 300, incgrenade: 300, flashbang: 300,
  smokegrenade: 300, decoy: 300, planted_c4: 0, world: 0, '': 0
};

function killAwardFor(weapon) {
  const key = String(weapon || '').toLowerCase().replace(/^weapon_/, '').replace(/[- ]/g, '_');
  return Object.prototype.hasOwnProperty.call(KILL_AWARDS, key) ? KILL_AWARDS[key] : 0;
}

function parseArgs(argv) {
  const args = { gtDir: null, out: null, lodoDir: null, exclude: [], version: 'behavior-2025.12.1', seed: 20251226 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--out') args.out = next();
    else if (a === '--lodo-dir') args.lodoDir = next();
    else if (a === '--exclude') args.exclude.push(next());
    else if (a === '--version') args.version = next();
    else if (a === '--seed') args.seed = Number(next());
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

function bucketForRound(round, expectedStartMoney) {
  if (expectedStartMoney === 800) return 'pistol';
  if (round >= 25) return 'ot';
  const off = ((round - 1) % 12) + 1;
  if (off <= 3) return 'early';
  if (off >= 11) return 'late';
  return 'mid';
}

function playerTagForEquip(equip) {
  if (equip >= TAG_THRESHOLDS[0]) return 'full';
  if (equip >= TAG_THRESHOLDS[1]) return 'half';
  if (equip >= TAG_THRESHOLDS[2]) return 'force';
  return 'eco';
}

function quantile(sorted, p) {
  if (!sorted.length) return 0;
  if (sorted.length === 1) return sorted[0];
  const pos = Math.min(1, Math.max(0, p)) * (sorted.length - 1);
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
}

function solveLinearSystem(A, b) {
  const n = A.length;
  const M = A.map((row, i) => [...row, b[i]]);
  for (let col = 0; col < n; col++) {
    let pivot = col;
    for (let r = col + 1; r < n; r++) {
      if (Math.abs(M[r][col]) > Math.abs(M[pivot][col])) pivot = r;
    }
    if (Math.abs(M[pivot][col]) < 1e-12) continue;
    [M[col], M[pivot]] = [M[pivot], M[col]];
    const pv = M[col][col];
    for (let j = col; j <= n; j++) M[col][j] /= pv;
    for (let r = 0; r < n; r++) {
      if (r === col || Math.abs(M[r][col]) < 1e-15) continue;
      const factor = M[r][col];
      for (let j = col; j <= n; j++) M[r][j] -= factor * M[col][j];
    }
  }
  return M.map(row => row[n]);
}

function fitLinear(rows, featureFn, targetFn, ridge = 1e-2) {
  const X = rows.map(featureFn);
  const y = rows.map(targetFn);
  const n = X[0].length;
  const A = Array.from({ length: n }, () => new Array(n).fill(0));
  const b = new Array(n).fill(0);
  for (let k = 0; k < X.length; k++) {
    const x = X[k];
    for (let i = 0; i < n; i++) {
      b[i] += x[i] * y[k];
      for (let j = 0; j < n; j++) A[i][j] += x[i] * x[j];
    }
  }
  for (let i = 0; i < n; i++) if (i > 0) A[i][i] += ridge;
  const w = solveLinearSystem(A, b);
  return { weights: w, predict: x => x.reduce((s, v, i) => s + v * w[i], 0) };
}

function residualTable(residuals) {
  const probs = RESIDUAL_PROBS;
  if (!residuals.length) return { probabilities: [0.1, 0.5, 0.9], quantiles: [-1000, 0, 1000] };
  const sorted = [...residuals].sort((a, b) => a - b);
  return {
    probabilities: probs,
    quantiles: probs.map(p => Number(quantile(sorted, p).toFixed(2)))
  };
}

// Deterministic CART-style tree over numeric features; multi-class leaf probs.
function buildTree(indices, labels, features, depth, maxDepth, opts) {
  const counts = [0, 0, 0, 0];
  for (const i of indices) counts[labels[i]] += 1;
  const n = indices.length;
  const probs = counts.map(c => Number(((c + opts.laplace) / (n + 4 * opts.laplace)).toFixed(6)));
  const leaf = { probabilities: probs, samples: n };
  const impurity = 1 - counts.reduce((s, c) => s + (c / n) ** 2, 0);
  if (depth >= maxDepth || n < 2 * opts.minSamples || impurity <= 1e-9) return leaf;
  let best = null;
  const featureCount = features[indices[0]].length;
  for (let fi = 0; fi < featureCount; fi++) {
    const vals = [...new Set(indices.map(i => features[i][fi]))].sort((a, b) => a - b);
    if (vals.length <= 1) continue;
    let cands = [];
    for (let k = 0; k < vals.length - 1; k++) cands.push((vals[k] + vals[k + 1]) / 2);
    if (cands.length > 24) {
      const sampled = [];
      for (let k = 0; k < 24; k++) sampled.push(cands[Math.round((k * (cands.length - 1)) / 23)]);
      cands = [...new Set(sampled)];
    }
    for (const thr of cands) {
      const L = [];
      const R = [];
      const lc = [0, 0, 0, 0];
      const rc = [0, 0, 0, 0];
      for (const i of indices) {
        if (features[i][fi] <= thr) { L.push(i); lc[labels[i]] += 1; }
        else { R.push(i); rc[labels[i]] += 1; }
      }
      if (L.length < opts.minSamples || R.length < opts.minSamples) continue;
      const il = 1 - lc.reduce((s, c) => s + (c / L.length) ** 2, 0);
      const ir = 1 - rc.reduce((s, c) => s + (c / R.length) ** 2, 0);
      const weighted = (L.length * il + R.length * ir) / n;
      const gain = impurity - weighted;
      if (!best || gain > best.gain + 1e-12) best = { gain, fi, thr, L, R };
    }
  }
  if (!best || best.gain < 1e-5) return leaf;
  return {
    feature: best.fi,
    threshold: Number(best.thr.toFixed(4)),
    left: buildTree(best.L, labels, features, depth + 1, maxDepth, opts),
    right: buildTree(best.R, labels, features, depth + 1, maxDepth, opts)
  };
}

function round2(v) {
  return Number(Number(v).toFixed(2));
}

function loadDemos(gtDir, exclude) {
  const index = JSON.parse(fs.readFileSync(path.join(gtDir, 'index.json'), 'utf8'));
  const slugs = index.demos.map(d => d.slug).filter(s => !exclude.includes(s));
  return slugs.map(slug => ({
    slug,
    gt: JSON.parse(fs.readFileSync(path.join(gtDir, `${slug}.json`), 'utf8'))
  }));
}

function collectTrainingRows(demos) {
  const teamRows = [];
  const playerRows = [];
  const killAwards = [];
  const lateSpend = [];
  const deathMap = new Map();
  const staticMap = new Map();
  const allKills = [];
  for (const { gt } of demos) {
    const rounds = gt.rounds;
    for (let ri = 0; ri < rounds.length; ri++) {
      const r = rounds[ri];
      const prev = ri > 0 ? rounds[ri - 1] : null;
      const halfStart = !!r.halfStart;
      for (const kill of r.kills || []) {
        if (!kill.attacker || kill.suicide) continue;
        const sameTeam = kill.attackerTeam && kill.victimTeam && kill.attackerTeam === kill.victimTeam;
        const isTk = !!kill.teamkill || (!!sameTeam && kill.attacker !== kill.victim);
        const award = isTk ? -300 : killAwardFor(kill.weapon);
        allKills.push(award);
      }
      for (const side of ['CT', 'T']) {
        const team = r.teams[side];
        const players = Object.values(team.players);
        const prevSidePlayers = new Map();
        if (prev && !halfStart) {
          for (const p of Object.values(prev.teams[side]?.players || {})) prevSidePlayers.set(p.steamid, p);
        }
        let alivePrev = 0;
        let prevEquipSum = 0;
        let prevN35 = 0;
        for (const p of players) {
          let alive;
          let prevEquip;
          if (halfStart || !prev) {
            alive = true;
            prevEquip = 0;
          } else {
            const pp = prevSidePlayers.get(p.steamid);
            alive = !!(pp && pp.aliveAtEnd);
            prevEquip = alive ? pp.equipValue : 0;
          }
          if (alive) {
            alivePrev += 1;
            prevEquipSum += prevEquip;
            if (prevEquip >= 3500) prevN35 += 1;
          }
          playerRows.push({
            side,
            bucket: bucketForRound(r.round, r.expectedStartMoney),
            round: r.round,
            teamTag: team.structureTag,
            prevAlive: alive,
            prevEquip,
            pre: p.preBuyMoney,
            spent: p.spent,
            equip: p.equipValue,
            lateSpend: p.lateSpend || 0
          });
          if ((p.lateSpend || 0) > 0) lateSpend.push(p.lateSpend);
        }
        const equips = players.map(p => p.equipValue);
        const eqMean = equips.reduce((s, v) => s + v, 0) / (equips.length || 1);
        const eqMin = Math.min(...equips);
        const eqMax = Math.max(...equips);
        const nGe = t => equips.filter(e => e >= t).length;
        const tags = players.map(p => playerTagForEquip(p.equipValue));
        const votes = tag => tags.filter(t => t === tag).length;
        const bucket = bucketForRound(r.round, r.expectedStartMoney);
        const enemyScore = r.scoreBefore[side];
        const localScore = r.scoreBefore[side === 'CT' ? 'T' : 'CT'];
        teamRows.push({
          side,
          sideT: side === 'T' ? 1 : 0,
          bucket,
          round: r.round,
          tag: team.structureTag,
          pre: team.totals.preBuyMoney,
          post: team.totals.postBuyMoney,
          spent: team.totals.spent,
          equip: team.totals.equipValue,
          eqMean,
          eqMin,
          eqMax,
          n35: nGe(3500),
          n25: nGe(2500),
          n20: nGe(2000),
          n15: nGe(1500),
          n10: nGe(1000),
          votes: [votes('full'), votes('half'), votes('force'), votes('eco')],
          alivePrev,
          prevEquipSum,
          prevN35,
          lossStreak: r.lossStreakBefore[side],
          scoreDiff: enemyScore - localScore
        });
        // Outcome death pattern table (enemy side perspective).
        if (r.round <= Number.MAX_SAFE_INTEGER) {
          const enemyDeaths = players.filter(p => !p.aliveAtEnd).length;
          const opposite = side === 'CT' ? 'T' : 'CT';
          const localDeaths = Object.values(r.teams[opposite].players).filter(p => !p.aliveAtEnd).length;
          const bomb = r.exploded ? 'exploded' : r.defused ? 'defused' : r.planted ? 'planted' : 'none';
          const won = r.winner === side;
          const key = `${side}|${won}|${bomb}`;
          if (!deathMap.has(key)) deathMap.set(key, { side, won, bomb, patterns: new Map() });
          const entry = deathMap.get(key);
          const pkey = `${enemyDeaths}|${localDeaths}`;
          entry.patterns.set(pkey, (entry.patterns.get(pkey) || 0) + 1);
        }
        // Static prior bucket accumulation.
        const skey = `${side}|${bucket}`;
        if (!staticMap.has(skey)) staticMap.set(skey, { side, bucket, pre: [], post: [], spent: [], equip: [], tags: [0, 0, 0, 0] });
        const s = staticMap.get(skey);
        s.pre.push(team.totals.preBuyMoney);
        s.post.push(team.totals.postBuyMoney);
        s.spent.push(team.totals.spent);
        s.equip.push(team.totals.equipValue);
        s.tags[TAG_CLASSES.indexOf(team.structureTag)] += 1;
      }
    }
  }
  return { teamRows, playerRows, allKills, lateSpend, deathMap, staticMap };
}

function buildCalibration(demos, version, exclude) {
  const { teamRows, playerRows, allKills, lateSpend, deathMap, staticMap } = collectTrainingRows(demos);
  const labels = teamRows.map(r => TAG_CLASSES.indexOf(r.tag));
  const indices = teamRows.map((_, i) => i);

  // Feature builders matching Rust estimator.rs.
  const policyFeatures = teamRows.map(r => [
    r.sideT,
    r.bucket === 'pistol' ? 1 : 0,
    r.bucket === 'early' ? 1 : 0,
    r.bucket === 'late' ? 1 : 0,
    r.bucket === 'ot' ? 1 : 0,
    r.pre,
    r.alivePrev,
    r.prevEquipSum,
    r.prevN35,
    r.lossStreak,
    r.scoreDiff,
    r.round
  ]);
  const tagFeatures = teamRows.map(r => [
    r.sideT,
    r.bucket === 'pistol' ? 1 : 0,
    r.bucket === 'early' ? 1 : 0,
    r.bucket === 'late' ? 1 : 0,
    r.bucket === 'ot' ? 1 : 0,
    r.pre,
    r.post,
    r.spent,
    r.eqMean,
    r.eqMin,
    r.eqMax,
    r.n35,
    r.n25,
    r.n20,
    r.n15,
    r.n10,
    ...r.votes,
    r.alivePrev,
    r.prevEquipSum
  ]);

  // Trees: policy is used for latent sample dynamics; tag tree for output.
  const policyTree = buildTree(indices, labels, policyFeatures, 0, 4, { minSamples: 10, laplace: 0.3 });
  const tagTree = buildTree(indices, labels, tagFeatures, 0, 3, { minSamples: 10, laplace: 0.3 });

  const spendFeature = x => {
    const alive = x.prevAlive ? 1 : 0;
    const pre = Math.max(0, x.pre);
    const tag = x.teamTag;
    const half = tag === 'half' ? 1 : 0;
    const force = tag === 'force' ? 1 : 0;
    const eco = tag === 'eco' ? 1 : 0;
    return [
      1,
      x.side === 'T' ? 1 : 0,
      alive,
      x.prevAlive ? x.prevEquip / 1000 : 0,
      pre / 1000,
      Math.max(0, pre - 5200) / 1000,
      x.bucket === 'pistol' ? 1 : 0,
      x.bucket === 'early' ? 1 : 0,
      x.bucket === 'late' ? 1 : 0,
      x.bucket === 'ot' ? 1 : 0,
      half,
      half * alive,
      force,
      force * alive,
      eco,
      eco * alive
    ];
  };
  const equipFeature = (x, spent) => {
    const alive = x.prevAlive ? 1 : 0;
    const sp = Math.max(0, spent === undefined ? x.spent : spent) / 1000;
    const prev = x.prevAlive ? x.prevEquip / 1000 : 0;
    const tag = x.teamTag;
    return [
      1,
      x.side === 'T' ? 1 : 0,
      alive,
      prev,
      sp,
      x.bucket === 'pistol' ? 1 : 0,
      x.bucket === 'early' ? 1 : 0,
      x.bucket === 'late' ? 1 : 0,
      x.bucket === 'ot' ? 1 : 0,
      alive * sp,
      alive * prev,
      tag === 'half' ? 1 : 0,
      tag === 'force' ? 1 : 0,
      tag === 'eco' ? 1 : 0
    ];
  };
  const spendFit = fitLinear(playerRows, spendFeature, x => x.spent);
  const preBin = pre => (pre < 1500 ? 0 : pre < 3000 ? 1 : pre < 5000 ? 2 : pre < 8000 ? 3 : 4);
  const spendResidualAll = [];
  const spendResidualGroups = {};
  for (const row of playerRows) {
    const pred = spendFit.predict(spendFeature(row));
    const clamped = Math.max(0, Math.min(row.pre, pred));
    const res = row.spent - clamped;
    spendResidualAll.push(res);
    const ak = row.prevAlive ? 'a' : 'd';
    const sk = row.side === 'CT' ? 'c' : 't';
    for (const key of [
      `${sk}_${ak}_${row.bucket}_pb${preBin(row.pre)}`,
      `${sk}_${ak}_${row.bucket}`,
      `${sk}_${ak}`,
      ak
    ]) {
      if (!spendResidualGroups[key]) spendResidualGroups[key] = [];
      spendResidualGroups[key].push(res);
    }
  }
  const equipFit = fitLinear(playerRows, x => equipFeature(x, x.spent), x => x.equip);
  const equipResidualAll = [];
  const equipResidualGroups = {};
  for (const row of playerRows) {
    const pred = equipFit.predict(equipFeature(row, row.spent));
    const clamped = Math.max(0, Math.min(8500, pred));
    const res = row.equip - clamped;
    equipResidualAll.push(res);
    const ak = row.prevAlive ? 'a' : 'd';
    const sk = row.side === 'CT' ? 'c' : 't';
    for (const key of [
      `${sk}_${ak}_${row.teamTag}_${row.bucket}`,
      `${sk}_${ak}_${row.teamTag}`,
      `${sk}_${ak}_${row.bucket}`,
      `${sk}_${ak}`,
      ak
    ]) {
      if (!equipResidualGroups[key]) equipResidualGroups[key] = [];
      equipResidualGroups[key].push(res);
    }
  }
  const groupedTables = groups => {
    const out = {};
    for (const [key, values] of Object.entries(groups)) {
      // Leaf-level (pb / tag+bucket) tables need enough samples; parent
      // tables (a / d / a_bucket / a_tag) are generally well populated.
      const parts = key.split('_').length;
      const isLeaf = key.includes('_pb') || parts >= 4;
      const minSamples = isLeaf ? 25 : parts === 3 ? 18 : 15;
      if (values.length >= minSamples) out[key] = residualTable(values);
    }
    return out;
  };

  // Kill award distribution (all non-suicide kills from training rounds).
  const awardCounts = new Map();
  for (const a of allKills) awardCounts.set(a, (awardCounts.get(a) || 0) + 1);
  const killAwardDist = [...awardCounts.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([value, count]) => ({ value, weight: Number((count / Math.max(1, allKills.length)).toFixed(6)) }));
  const meanKillAward = allKills.length
    ? allKills.filter(a => a > 0).reduce((s, v) => s + v, 0) / Math.max(1, allKills.filter(a => a > 0).length)
    : 350;
  const positiveLate = lateSpend.filter(v => v > 0).sort((a, b) => a - b);
  const lateProb = playerRows.length ? lateSpend.length / playerRows.length : 0.038;
  const lateTable = residualTable(lateSpend);

  const deathOutcomes = [...deathMap.values()]
    .sort((a, b) => `${a.side}${a.won}${a.bomb}`.localeCompare(`${b.side}${b.won}${b.bomb}`))
    .map(entry => ({
      side: entry.side,
      won: entry.won,
      bomb: entry.bomb,
      patterns: [...entry.patterns.entries()]
        .map(([k, weight]) => {
          const [enemy_deaths, local_deaths] = k.split('|').map(Number);
          return { enemyDeaths: enemy_deaths, localDeaths: local_deaths, weight };
        })
        .sort((a, b) => b.weight - a.weight)
    }));

  const staticPrior = [...staticMap.values()]
    .sort((a, b) => `${a.side}${a.bucket}`.localeCompare(`${b.side}${b.bucket}`))
    .map(entry => {
      const stat = (arr) => {
        const sorted = [...arr].sort((a, b) => a - b);
        return {
          mean: round2(sorted.reduce((s, v) => s + v, 0) / sorted.length),
          p10: round2(quantile(sorted, 0.1)),
          p90: round2(quantile(sorted, 0.9))
        };
      };
      const pre = stat(entry.pre);
      const post = stat(entry.post);
      const spent = stat(entry.spent);
      const equip = stat(entry.equip);
      const total = entry.tags.reduce((s, v) => s + v, 0);
      const smoothed = entry.tags.map(c => Number(((c + 0.5) / (total + 2)).toFixed(6)));
      return {
        side: entry.side,
        bucket: entry.bucket,
        preMean: pre.mean, preP10: pre.p10, preP90: pre.p90,
        postMean: post.mean, postP10: post.p10, postP90: post.p90,
        spentMean: spent.mean, spentP10: spent.p10, spentP90: spent.p90,
        equipMean: equip.mean, equipP10: equip.p10, equipP90: equip.p90,
        buyTag: smoothed
      };
    });

  return {
    version,
    notes: [
      'aggregate behavior calibration fitted from offline demo corpus ground truth (no player identifiers or raw rows stored)',
      `trained demos: ${demos.length}${exclude && exclude.length ? `; excluded: ${exclude.length}` : ''}`,
      'team tag tree: CART depth 3; policy tree: CART depth 4; linear spend/equip with residual quantiles',
      'domain shift risk: pro-play corpus; calibrate against local friend-stack sessions later'
    ],
    teamPolicyTree: policyTree,
    teamTagTree: tagTree,
    spendModel: {
      featureNames: SPEND_FEATURES,
      weights: spendFit.weights.map(v => Number(v.toFixed(6))),
      residualProbabilities: RESIDUAL_PROBS,
      residualQuantiles: residualTable(spendResidualAll).quantiles,
      residualQuantilesByGroup: groupedTables(spendResidualGroups),
      minValue: 0,
      maxValue: 0
    },
    equipModel: {
      featureNames: EQUIP_FEATURES,
      weights: equipFit.weights.map(v => Number(v.toFixed(6))),
      residualProbabilities: RESIDUAL_PROBS,
      residualQuantiles: residualTable(equipResidualAll).quantiles,
      residualQuantilesByGroup: groupedTables(equipResidualGroups),
      minValue: 0,
      maxValue: 8500
    },
    playerTagThresholds: TAG_THRESHOLDS,
    killAwardDistribution: killAwardDist,
    unknownWeaponAwardMean: round2(meanKillAward),
    kdaKillAwardMean: round2(meanKillAward),
    lateSpendProbability: Number(lateProb.toFixed(6)),
    lateSpendProbabilities: positiveLate.length ? lateTable.probabilities : [0.1, 0.5, 0.9],
    lateSpendQuantiles: positiveLate.length
      ? RESIDUAL_PROBS.map(p => round2(quantile(positiveLate, p)))
      : [100, 450, 900],
    deathOutcomes,
    staticPrior,
    intervalInflation: 1.0,
    intervalInflationMoney: 1.25,
    intervalInflationEquip: 1.0,
    scoreboardMoneySigma: 150,
    scoreboardEquipSigma: 200
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/enemy-economy/calibrate_enemy_economy.mjs --ground-truth-dir <dir> (--out <json> | --lodo-dir <dir>) [--exclude <slug> ...] [--version <v>]');
    process.exit(0);
  }
  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', '..');
  const gtDir = args.gtDir || path.join(repoRoot, 'eval', 'enemy-economy', 'ground-truth');
  const allDemos = loadDemos(gtDir, []);
  if (args.lodoDir) {
    const outDir = path.resolve(args.lodoDir);
    fs.mkdirSync(outDir, { recursive: true });
    const full = buildCalibration(allDemos, args.version, []);
    fs.writeFileSync(path.join(outDir, 'full.json'), JSON.stringify(full, null, 2) + '\n');
    for (const demo of allDemos) {
      const demos = loadDemos(gtDir, [demo.slug]);
      const foldVersion = `${args.version}-fold-${demo.slug}`;
      const model = buildCalibration(demos, foldVersion, [demo.slug]);
      model.notes.push('LODO fold model: held-out demo excluded from fitting');
      fs.writeFileSync(path.join(outDir, `fold-${demo.slug}.json`), JSON.stringify(model, null, 2) + '\n');
      console.log(JSON.stringify({ fold: demo.slug, version: foldVersion, out: path.join(outDir, `fold-${demo.slug}.json`) }));
    }
    console.log(JSON.stringify({ full: path.join(outDir, 'full.json'), demos: allDemos.length }));
  } else {
    const demos = allDemos.filter(d => !args.exclude.includes(d.slug));
    const model = buildCalibration(demos, args.version, args.exclude);
    const outPath = path.resolve(args.out || path.join(repoRoot, 'fixtures', 'enemy-economy', 'behavior-2025.12.json'));
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, JSON.stringify(model, null, 2) + '\n');
    console.log(JSON.stringify({ out: outPath, version: model.version, demos: demos.length, teamRows: model.staticPrior.length }));
  }
}

main();
