#!/usr/bin/env node
// Pilot / feasibility enemy-economy estimators for the offline harness.
// NOT the final estimator: these are simple baselines/probes used to validate
// the ground-truth/observables/evaluation pipeline and to compare evidence
// regimes (static prior, public-only rules particle filter, +killfeed, +scoreboard).
//
// Reads observables JSONL (never ground truth) and emits prediction JSONL.

import fs from 'node:fs';
import path from 'node:path';

const BUY_CLASSES = ['full', 'half', 'force', 'eco'];
const PARTICLE_COUNT = 240;

function parseArgs(argv) {
  const args = { observables: null, outDir: null, modes: 'prior,public,killfeed,scoreboard_money', particles: PARTICLE_COUNT };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--observables') args.observables = next();
    else if (a === '--out-dir') args.outDir = next();
    else if (a === '--modes') args.modes = next();
    else if (a === '--particles') args.particles = Number(next());
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function hashSeed(text) {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function pickWeighted(rng, probs) {
  let r = rng();
  for (let i = 0; i < probs.length; i++) {
    r -= probs[i];
    if (r <= 0) return i;
  }
  return probs.length - 1;
}

function percentile(sorted, p) {
  if (!sorted.length) return null;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.floor(p * (sorted.length - 1))));
  return sorted[idx];
}

function summarizeParticles(values, round = true) {
  const sorted = [...values].sort((a, b) => a - b);
  const mean = values.reduce((s, v) => s + v, 0) / values.length;
  const p10 = percentile(sorted, 0.1);
  const p90 = percentile(sorted, 0.9);
  return {
    point: round ? Math.round(mean) : mean,
    low: round ? Math.round(p10) : p10,
    high: round ? Math.round(p90) : p90
  };
}

function tagFromGear(gear) {
  if (gear >= 4000) return 'full';
  if (gear >= 2000) return 'half';
  if (gear >= 1000) return 'force';
  return 'eco';
}

function buyProbabilities(round, avgCash, avgGear, slots, side) {
  const isPistol = round.halfStart && round.expectedStartMoney === 800;
  if (isPistol) return [0.0, 0.0, 0.05, 0.95]; // structural tag is always eco on pistol rounds
  const fullTarget = side === 'CT' ? 5300 : 5100;
  const halfTarget = 3500;
  const forceTarget = 1900;
  const fullCost = (p) => Math.max(0, fullTarget - p.gear);
  const halfCost = (p) => Math.max(0, halfTarget - p.gear);
  const forceCost = (p) => Math.max(0, forceTarget - p.gear);
  const canAfford = (fn, ratio = 0.9) =>
    slots.filter(p => p.cash >= Math.max(700, fn(p) * ratio) || p.gear >= fullTarget * 0.75).length;
  const fullCount = canAfford(fullCost);
  const halfCount = canAfford(halfCost);
  const forceCount = canAfford(forceCost);
  if (fullCount >= 3) return [0.7, 0.16, 0.08, 0.06];
  if (halfCount >= 3) return [0.32, 0.34, 0.21, 0.13];
  if (forceCount >= 2) return [0.08, 0.18, 0.42, 0.32];
  return [0.01, 0.04, 0.17, 0.78];
}

function targetSpendFor(tag, side, isPistol, rng) {
  // Hand-tuned behavioral spend prior (~price-table template cost for the tag).
  const base =
    tag === 'full'
      ? side === 'CT'
        ? 3500
        : 3300
      : tag === 'half'
        ? 2850
        : tag === 'force'
          ? 1550
          : isPistol
            ? 650
            : 500;
  return base * (0.72 + rng() * 0.56);
}

function targetGearFor(tag, side, rng) {
  const base = {
    full: side === 'CT' ? 5550 : 5250,
    half: side === 'CT' ? 3650 : 3450,
    force: side === 'CT' ? 2000 : 1800,
    eco: 880
  }[tag];
  return base * (0.82 + rng() * 0.36);
}

function simulateBuyStep(particle, ctx, rng) {
  const { round, side, enemySide, modeFlags } = ctx;
  const isPistol = round.halfStart && round.expectedStartMoney === 800;
  const preBuy = particle.slots.reduce((s, p) => s + p.cash, 0);
  let teamTag;
  if (isPistol) {
    teamTag = 'eco';
  } else {
    const avgCash = preBuy / 5;
    const avgGear = particle.slots.reduce((s, p) => s + p.gear, 0) / 5;
    const probs = buyProbabilities(round, avgCash, avgGear, particle.slots, side);
    teamTag = BUY_CLASSES[pickWeighted(rng, probs)];
  }
  particle.teamTag = teamTag;
  for (const slot of particle.slots) {
    const preCash = slot.cash;
    const targetSpend = targetSpendFor(teamTag, side, isPistol, rng);
    const spend = Math.min(preCash, targetSpend);
    slot.spent = spend;
    slot.cash = preCash - spend;
    const targetGear = targetGearFor(teamTag, side, rng);
    // If the slot could not afford the tag's typical spend, its gear is lower.
    const gearScale = preCash < targetSpend * 0.55 ? 0.55 + 0.45 * (preCash / Math.max(1, targetSpend)) : 1;
    slot.gear = Math.max(200, targetGear * gearScale);
  }
  particle.preBuy = preBuy;
  particle.postBuy = particle.slots.reduce((s, p) => s + p.cash, 0);
  particle.spent = particle.slots.reduce((s, p) => s + p.spent, 0);
  particle.equip = particle.slots.reduce((s, p) => s + p.gear, 0);
}

function incomeUpdate(particle, ctx, rng) {
  const { round, enemySide, outcome, modeFlags, roster, rosterIds } = ctx;
  const won = outcome.winner === enemySide;
  const objective = !!(outcome.defused || outcome.exploded);
  const winReward = objective ? 3500 : 3250;
  const plantedDefused = !!(outcome.planted && outcome.defused);
  const kills = ctx.kills || [];
  const enemyKills = kills.filter(k => k.attackerTeam === enemySide && !k.teamkill && !k.suicide);
  const enemyDeaths = new Set(kills.filter(k => k.victimTeam === enemySide).map(k => k.victim));
  const tDeaths = new Set(kills.filter(k => k.victimTeam === 'T').map(k => k.victim));
  const tDeathCount = tDeaths.size;
  const perPlayerKillAwards = new Map();
  for (const k of enemyKills) {
    perPlayerKillAwards.set(k.attacker, (perPlayerKillAwards.get(k.attacker) || 0) + (k.award || 0));
  }
  // Which slot gets the unknown planter/defuser bonus (if enemy team has one).
  const bonusTeam =
    (enemySide === 'T' && outcome.planted) || (enemySide === 'CT' && outcome.defused) ? 300 : 0;
  const bonusSlot = bonusTeam ? Math.floor(rng() * 5) : -1;
  // Public-only latent kill awards for the round.
  let publicKillAwardsPerSlot = [0, 0, 0, 0, 0];
  let publicTDeathCount = null;
  if (!modeFlags.killfeed) {
    const teamKills = Math.floor(rng() * 6); // 0..5 enemy kills latent
    for (let i = 0; i < teamKills; i++) {
      const idx = Math.floor(rng() * 5);
      publicKillAwardsPerSlot[idx] += rng() < 0.2 ? 600 : rng() < 0.9 ? 300 : 900;
    }
    publicTDeathCount = Math.floor(rng() * 6);
  }
  for (let idx = 0; idx < 5; idx++) {
    const slot = particle.slots[idx];
    const steamid = rosterIds ? roster[idx]?.steamid : null;
    let income = 0;
    if (won) {
      income += winReward;
    } else {
      const dead = modeFlags.killfeed ? !!(steamid && enemyDeaths.has(steamid)) : false;
      const timeoutZero =
        modeFlags.killfeed && enemySide === 'T' && !outcome.planted && !dead && tDeathCount < 5;
      if (!timeoutZero) {
        const lb = outcome.lossBonusPaid ? outcome.lossBonusPaid[enemySide] : null;
        income += lb ?? 1900;
        if (enemySide === 'T' && plantedDefused) income += 600;
      }
    }
    if (enemySide === 'CT') {
      const deaths = modeFlags.killfeed ? tDeathCount : publicTDeathCount;
      income += 50 * deaths;
    }
    if (modeFlags.killfeed) {
      if (steamid) income += perPlayerKillAwards.get(steamid) || 0;
    } else {
      income += publicKillAwardsPerSlot[idx];
    }
    if (idx === bonusSlot) income += bonusTeam;
    slot.cash = Math.min(16000, slot.cash + Math.max(0, income));
    if (modeFlags.killfeed) {
      const dead = !!(steamid && enemyDeaths.has(steamid));
      if (dead) slot.gear = 200;
    } else {
      // Public-only: approximate survival probability from round outcome.
      const surviveProb = won ? 0.6 : 0.3;
      if (rng() > surviveProb) slot.gear = 200;
    }
  }
}

function updateRoster(particle, rosterIds, round, enemySide) {
  // Align particle slots to current enemy roster order (sorted steamids) when
  // roster is available. On half start / roster switch, keep slots by index.
  if (!rosterIds || rosterIds.length !== 5) return;
  if (!particle.rosterIds) {
    particle.rosterIds = rosterIds.slice();
    return;
  }
  if (particle.rosterIds.join(',') !== rosterIds.join(',')) {
    // Remap slots by steamid when possible.
    const oldMap = new Map(particle.rosterIds.map((id, idx) => [id, particle.slots[idx]]));
    particle.slots = rosterIds.map((id, idx) => oldMap.get(id) || { cash: 800, gear: 200, spent: 0 });
    particle.rosterIds = rosterIds.slice();
  }
}

function runParticleMode(mode, records, options) {
  const modeFlags = {
    prior: false,
    public: { killfeed: false, scoreboardKda: false, scoreboardMoney: false },
    killfeed: { killfeed: true, scoreboardKda: true, scoreboardMoney: false },
    scoreboard_money: { killfeed: true, scoreboardKda: true, scoreboardMoney: true }
  }[mode];
  const N = options.particles;
  const groups = new Map();
  for (const rec of records) {
    const key = `${rec.demo}|${rec.pov.steamid}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(rec);
  }
  const predictions = [];
  for (const [key, groupRecords] of groups.entries()) {
    groupRecords.sort((a, b) => a.round - b.round);
    const rng = mulberry32(hashSeed(`${key}|${mode}`));
    let particles = [];
    for (const rec of groupRecords) {
      const round = rec.publicBefore;
      const enemySide = rec.enemySide;
      const roster = rec.scoreboardKdaFreeze.filter(p => p.side === enemySide).sort((a, b) => a.steamid.localeCompare(b.steamid));
      const rosterIds = modeFlags.scoreboardKda || modeFlags.killfeed ? roster.map(p => p.steamid) : null;
      if (!particles.length) {
        particles = Array.from({ length: N }, () => ({
          slots: Array.from({ length: 5 }, () => ({ cash: 800, gear: 200, spent: 0 })),
          rosterIds: null,
          teamTag: 'eco',
          preBuy: 4000,
          postBuy: 0,
          spent: 0,
          equip: 0
        }));
      }
      for (const p of particles) {
        if (round.halfStart) {
          for (const slot of p.slots) {
            slot.cash = round.expectedStartMoney ?? 800;
            slot.gear = 200;
            slot.spent = 0;
          }
        }
        updateRoster(p, rosterIds, round, enemySide);
        simulateBuyStep(p, { round, side: enemySide, enemySide, modeFlags }, rng);
      }
      // Prediction targets from particles.
      const preBuyArr = particles.map(p => p.preBuy);
      const postBuyArr = particles.map(p => p.postBuy);
      const spentArr = particles.map(p => p.spent);
      const equipArr = particles.map(p => p.equip);
      const predPost = summarizeParticles(postBuyArr);
      const predEquip = summarizeParticles(equipArr);
      let predSpent = summarizeParticles(spentArr);
      let predPre = summarizeParticles(preBuyArr);
      let obsMoneyById = null;
      if (modeFlags.scoreboardMoney) {
        obsMoneyById = new Map(rec.scoreboardMoneyFreeze.filter(r => r.side === enemySide).map(r => [r.steamid, r]));
        if (obsMoneyById.size === 5) {
          const obsPost = [...obsMoneyById.values()].reduce((s, r) => s + r.moneyPostBuy, 0);
          const obsEquip = [...obsMoneyById.values()].reduce((s, r) => s + r.equipmentValue, 0);
          predPost.point = obsPost;
          predPost.low = obsPost;
          predPost.high = obsPost;
          predEquip.point = obsEquip;
          predEquip.low = obsEquip;
          predEquip.high = obsEquip;
          const obsSpent = preBuyArr.map(v => v - obsPost);
          predSpent = summarizeParticles(obsSpent);
          // Correct particle state to observed post-buy cash/equip for future rounds.
          for (const p of particles) {
            for (let idx = 0; idx < 5; idx++) {
              const id = rosterIds?.[idx];
              const obs = id ? obsMoneyById.get(id) : null;
              if (obs) {
                p.slots[idx].cash = obs.moneyPostBuy;
                p.slots[idx].gear = obs.equipmentValue;
              }
            }
            p.postBuy = obsPost;
            p.equip = obsEquip;
          }
        }
      }
      // Buy tag distribution from sampled team tags; per-player tag from gear.
      const tagDist = Object.fromEntries(BUY_CLASSES.map(c => [c, 0]));
      for (const p of particles) tagDist[p.teamTag] = (tagDist[p.teamTag] || 0) + 1;
      const normDist = Object.fromEntries(BUY_CLASSES.map(c => [c, Number((tagDist[c] / N).toFixed(4))]));
      const pointTag = BUY_CLASSES.reduce((best, c) => (tagDist[c] > tagDist[best] ? c : best), 'eco');
      const targets = {
        team_pre_buy_money: predPre,
        team_post_buy_money: predPost,
        team_spent: predSpent,
        team_equip_value: predEquip,
        team_buy_tag: { point: pointTag, distribution: normDist }
      };
      if (rosterIds) {
        targets.players = {};
        for (let idx = 0; idx < 5; idx++) {
          const id = roster[idx]?.steamid;
          if (!id) continue;
          const preArr = particles.map(p => p.slots[idx].cash + p.slots[idx].spent);
          const postArr = particles.map(p => p.slots[idx].cash);
          const spentArrP = particles.map(p => p.slots[idx].spent);
          const gearArr = particles.map(p => p.slots[idx].gear);
          let ppPost = summarizeParticles(postArr);
          let ppEquip = summarizeParticles(gearArr);
          let ppPre = summarizeParticles(preArr);
          let ppSpent = summarizeParticles(spentArrP);
          if (obsMoneyById) {
            const obs = obsMoneyById.get(id);
            if (obs) {
              ppPost = { point: obs.moneyPostBuy, low: obs.moneyPostBuy, high: obs.moneyPostBuy };
              ppEquip = { point: obs.equipmentValue, low: obs.equipmentValue, high: obs.equipmentValue };
              ppSpent = summarizeParticles(preArr.map(v => v - obs.moneyPostBuy));
            }
          }
          const tagCounts = Object.fromEntries(BUY_CLASSES.map(c => [c, 0]));
          for (const p of particles) tagCounts[tagFromGear(p.slots[idx].gear)] += 1;
          const pTag = BUY_CLASSES.reduce((best, c) => (tagCounts[c] > tagCounts[best] ? c : best), 'eco');
          targets.players[id] = {
            pre_buy_money: ppPre,
            post_buy_money: ppPost,
            spent: ppSpent,
            equip_value: ppEquip,
            buy_tag: {
              point: pTag,
              distribution: Object.fromEntries(BUY_CLASSES.map(c => [c, Number((tagCounts[c] / N).toFixed(4))]))
            }
          };
        }
      }
      predictions.push({
        demo: rec.demo,
        round: rec.round,
        side: enemySide,
        phase: 'freeze_end',
        targets,
        evidence:
          mode === 'prior'
            ? ['static_prior']
            : mode === 'public'
              ? ['public']
              : mode === 'killfeed'
                ? ['public', 'killfeed', 'roster_kda']
                : ['public', 'killfeed', 'roster_kda', 'scoreboard_money'],
        pov: rec.pov.steamid
      });
      // Apply round observations after prediction to update particles.
      for (const p of particles) {
        incomeUpdate(p, { round, enemySide, outcome: rec.roundEvents.outcome, modeFlags, roster, rosterIds, kills: rec.roundEvents.kills }, rng);
      }
    }
  }
  return predictions;
}

function calibrationBucket(round) {
  const isHalfStart = round === 1 || round === 13 || (round >= 25 && (round - 25) % 3 === 0);
  if (isHalfStart) return 'pistol';
  const earlyRounds = 2;
  const lateRounds = 1;
  if (round < 25) {
    const offset = ((round - 1) % 12) + 1;
    if (offset <= 1 + earlyRounds) return 'early';
    if (offset + lateRounds > 12) return 'late';
    return 'mid';
  }
  const offset = ((round - 25) % 3) + 1;
  if (offset <= 1 + earlyRounds) return 'early';
  if (offset + lateRounds > 3) return 'late';
  return 'mid';
}

const PRIORS = {
  pistol: { full: 0.15, half: 0.25, force: 0.35, eco: 0.25, avgMoney: 800, moneySpread: 150, avgEquip: 900, equipSpread: 800 },
  early: { full: 0.25, half: 0.3, force: 0.25, eco: 0.2, avgMoney: 2600, moneySpread: 1100, avgEquip: 2200, equipSpread: 1400 },
  mid: { full: 0.35, half: 0.25, force: 0.2, eco: 0.2, avgMoney: 3600, moneySpread: 1200, avgEquip: 2900, equipSpread: 1500 },
  late: { full: 0.15, half: 0.15, force: 0.2, eco: 0.5, avgMoney: 2200, moneySpread: 1500, avgEquip: 2000, equipSpread: 1700 }
};

function runPriorMode(records) {
  const predictions = [];
  for (const rec of records) {
    const bucket = calibrationBucket(rec.round);
    const p = PRIORS[bucket];
    const buyDist = { full: p.full, half: p.half, force: p.force, eco: p.eco };
    const pointTag = BUY_CLASSES.reduce((best, c) => (buyDist[c] > buyDist[best] ? c : best), 'eco');
    const money = p.avgMoney * 5;
    const spread = p.moneySpread * 5;
    const equip = p.avgEquip * 5;
    const equipSpread = p.equipSpread * 5;
    // Static prior heuristic assigns ~45% of money as remaining post-buy cash.
    const post = Math.round(money * 0.45);
    const postSpread = Math.round(spread * 0.7);
    predictions.push({
      demo: rec.demo,
      round: rec.round,
      side: rec.enemySide,
      phase: 'freeze_end',
      targets: {
        team_pre_buy_money: { point: money, low: Math.max(0, money - spread), high: money + spread },
        team_post_buy_money: { point: post, low: Math.max(0, post - postSpread), high: post + postSpread },
        team_spent: { point: money - post, low: Math.max(0, money - post - postSpread), high: money - post + postSpread },
        team_equip_value: { point: equip, low: Math.max(0, equip - equipSpread), high: equip + equipSpread },
        team_buy_tag: { point: pointTag, distribution: buyDist }
      },
      evidence: ['static_prior'],
      pov: rec.pov.steamid
    });
  }
  return predictions;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/enemy-economy/pilot_estimators.mjs --observables <observables.jsonl> --out-dir <dir> [--modes prior,public,killfeed,scoreboard_money]');
    process.exit(0);
  }
  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', '..');
  const obsPath = args.observables || path.join(repoRoot, 'eval', 'enemy-economy', 'observables.jsonl');
  const outDir = args.outDir || path.join(repoRoot, 'eval', 'enemy-economy', 'predictions');
  fs.mkdirSync(outDir, { recursive: true });
  const records = fs
    .readFileSync(obsPath, 'utf8')
    .split('\n')
    .map(l => l.trim())
    .filter(Boolean)
    .map(l => JSON.parse(l));
  for (const mode of args.modes.split(',').map(s => s.trim()).filter(Boolean)) {
    const predictions = mode === 'prior' ? runPriorMode(records) : runParticleMode(mode, records, { particles: args.particles });
    const outPath = path.join(outDir, `${mode}.jsonl`);
    fs.writeFileSync(outPath, predictions.map(p => JSON.stringify(p)).join('\n') + '\n');
    console.log(JSON.stringify({ mode, predictions: predictions.length, out: outPath }));
  }
}

main();
