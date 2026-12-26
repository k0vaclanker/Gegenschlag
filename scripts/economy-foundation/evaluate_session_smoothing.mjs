#!/usr/bin/env node
// Build simulated persisted sessions from the local demo observable corpus and
// evaluate the real engine `session.smooth` path against demo ground truth.
//
// Real demo-derived sessions/predictions stay under gitignored eval/ and are
// never committed. This harness exercises raw payload persistence, observation
// ledger ingestion, income derivation, causal prefix priors, player-aware
// smoothing and the protocol response end-to-end. It is offline-only.
//
// Usage:
//   node scripts/economy-foundation/evaluate_session_smoothing.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --observables eval/enemy-economy/observables.jsonl \
//     --sessions-dir eval/economy-foundation/iter5_sessions \
//     --out-dir eval/economy-foundation/iter5_session_predictions \
//     --engine target/release/gegenschlag-engine

import fs from 'node:fs';
import path from 'node:path';
import { spawn } from 'node:child_process';
import readline from 'node:readline';

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    observables: 'eval/enemy-economy/observables.jsonl',
    sessionsDir: 'eval/economy-foundation/iter5_sessions',
    outDir: 'eval/economy-foundation/iter5_session_predictions',
    engine: 'target/release/gegenschlag-engine',
    noiseSeed: 0xC0FFEE22,
    playerParticles: 256,
    playerTrajectories: 256,
    scenarios: 'prior_only_static,prior_only_prefix,sparse_ledger_none,sparse_ledger_prefix,dense_ledger_none,dense_ledger_prefix,sparse_team_prefix,dense_team_prefix'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--observables') args.observables = next();
    else if (a === '--sessions-dir') args.sessionsDir = next();
    else if (a === '--out-dir') args.outDir = next();
    else if (a === '--engine') args.engine = next();
    else if (a === '--noise-seed') args.noiseSeed = Number(next());
    else if (a === '--player-particles') args.playerParticles = Number(next());
    else if (a === '--player-trajectories') args.playerTrajectories = Number(next());
    else if (a === '--scenarios') args.scenarios = next();
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

// Small deterministic PRNG/normal for reproducible synthetic observation noise.
function hash32(text) {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h >>> 0;
}
function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
function normal(rng) {
  let u = 0, v = 0;
  while (u === 0) u = rng();
  while (v === 0) v = rng();
  return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v);
}
function noisy(truth, sigma, outlierProb, outlierAmount, seedText) {
  const rng = mulberry32(hash32(seedText) ^ 0x9E3779B9);
  let value = truth + normal(rng) * sigma;
  if (rng() < outlierProb) value += (rng() < 0.5 ? -outlierAmount : outlierAmount);
  return Math.max(0, value);
}

const r2 = v => (v == null || !Number.isFinite(v) ? null : Number(v.toFixed(2)));
function band(engineBand) {
  if (!engineBand || !Number.isFinite(engineBand.point)) return null;
  return {
    point: r2(engineBand.point),
    low: r2(engineBand.low),
    high: r2(engineBand.high),
    source: 'inferred',
    confidence: 'low'
  };
}
function sideKey(side) { return side === 'CT' ? 'CT' : 'T'; }
function sanitize(text) { return String(text).replace(/[^A-Za-z0-9_-]/g, '-').slice(0, 100); }

function makePayload(record, phase, tick, localDead) {
  const pub = record.publicBefore || {};
  const local = pub.localPlayer || null;
  const outcome = record.roundEvents?.outcome || {};
  const wins = {};
  for (const prev of record.__winsSoFar || []) wins[String(prev.round)] = prev.label;
  const scores = phase === 'over' ? (outcome.scoreAfter || pub.scoreBefore || {}) : (pub.scoreBefore || {});
  const streaks = phase === 'over' ? (outcome.lossStreakAfter || pub.lossStreakBefore || {}) : (pub.lossStreakBefore || {});
  const roundBlock = { phase, win_team: '', bomb: '' };
  if (phase === 'over') {
    roundBlock.win_team = outcome.winner || '';
    if (outcome.defused) roundBlock.bomb = 'defused';
    else if (outcome.exploded) roundBlock.bomb = 'exploded';
    else if (outcome.planted) roundBlock.bomb = 'planted';
  }
  const playerBlock = local ? {
    steamid: local.steamid,
    name: local.name,
    clan: '',
    observer_slot: 0,
    team: local.side,
    activity: 'playing',
    state: {
      health: String(phase === 'over' && localDead ? 0 : 100),
      armor: '100',
      helmet: Boolean(local.hasHelmet),
      defusekit: Boolean(local.hasDefuser),
      flashed: '0',
      smoked: '0',
      burning: '0',
      money: String(local.postBuyMoney ?? 0),
      round_kills: '0',
      round_killhs: '0',
      round_totaldmg: '0',
      equip_value: String(local.equipValue ?? 0)
    },
    match_stats: {
      kills: String(local.matchStatsBefore?.kills ?? 0),
      assists: String(local.matchStatsBefore?.assists ?? 0),
      deaths: String(local.matchStatsBefore?.deaths ?? 0),
      mvps: '0',
      score: '0'
    },
    weapons: { weapon_0: { name: local.side === 'T' ? 'weapon_knife_t' : 'weapon_knife', type: 'Knife', state: 'active' } }
  } : null;
  const payload = {
    provider: {
      name: 'Counter-Strike 2', appid: '730', version: '14000',
      steamid: record.pov.steamid, timestamp: String(1766656000 + Math.floor(tick / 64))
    },
    map: {
      mode: 'competitive', name: pub.map || 'de_dust2', phase: 'live', round: String(record.round),
      team_ct: { score: String(scores.CT ?? 0), consecutive_round_losses: String(streaks.CT ?? 0), timeouts_remaining: '4', matches_won_this_series: '0' },
      team_t: { score: String(scores.T ?? 0), consecutive_round_losses: String(streaks.T ?? 0), timeouts_remaining: '4', matches_won_this_series: '0' },
      num_matches_to_win_series: '0', round_wins: wins
    },
    round: roundBlock
  };
  if (playerBlock) payload.player = playerBlock;
  return payload;
}

function buildPayloadEntries(records) {
  const entries = [];
  let seq = 0;
  const winsSoFar = [];
  for (const record of records) {
    record.__winsSoFar = winsSoFar.map(w => ({ ...w }));
    const outcome = record.roundEvents?.outcome || {};
    const localId = record.publicBefore?.localPlayer?.steamid;
    const localDead = Boolean(localId && (record.roundEvents?.kills || []).some(k => k.victim === localId && !k.suicide));
    // One live freeze-end payload and one over payload per round.
    for (const [phase, offset] of [['live', 0], ['over', 500]]) {
      seq += 1;
      entries.push({
        seq,
        receivedAtMs: 1766656000000 + record.round * 1000 + seq,
        raw: makePayload(record, phase, record.round * 64000 + offset, localDead)
      });
    }
    if (outcome.winner) {
      let label = outcome.winner === 'CT' ? 'ct_win_elimination' : 't_win_elimination';
      if (outcome.reason === 'bomb_defused') label = 'ct_win_defuse';
      else if (outcome.reason === 'bomb_exploded') label = 't_win_bomb';
      winsSoFar.push({ round: record.round, label });
    }
  }
  for (const record of records) delete record.__winsSoFar;
  return entries;
}

function eventBatches(record) {
  const batches = [];
  const outcome = record.roundEvents?.outcome;
  if (outcome && outcome.winner) {
    const observation = {
      type: 'roundOutcome',
      winner: outcome.winner,
      reason: outcome.reason || undefined,
      planted: outcome.planted,
      defused: outcome.defused,
      exploded: outcome.exploded,
      planterId: outcome.planter || undefined,
      defuserId: outcome.defuser || undefined,
      source: 'gsi',
      confidence: 1.0
    };
    batches.push({
      batchId: `${record.__sid}-outcome-r${record.round}`,
      round: record.round,
      moment: 'round_end',
      observedAtMs: 1766656000000 + record.round * 1000,
      source: 'gsi',
      channel: 'public',
      confidence: 1.0,
      observations: [observation]
    });
  }
  const kills = (record.roundEvents?.kills || []).map(k => ({
    type: 'kill',
    attackerId: k.attacker || undefined,
    attackerName: k.attackerName || undefined,
    attackerSide: k.attackerTeam || undefined,
    victimId: k.victim || undefined,
    victimName: k.victimName || undefined,
    victimSide: k.victimTeam || undefined,
    weapon: k.weapon || undefined,
    headshot: Boolean(k.headshot),
    teamkill: Boolean(k.teamkill),
    suicide: Boolean(k.suicide),
    source: 'vision',
    confidence: 0.95
  }));
  if (kills.length) {
    batches.push({
      batchId: `${record.__sid}-kills-r${record.round}`,
      round: record.round,
      moment: 'live',
      observedAtMs: 1766656000000 + record.round * 1000 + 100,
      source: 'vision',
      channel: 'killfeed',
      confidence: 0.95,
      observations: kills
    });
  }
  return batches;
}

function moneyBatches(record, mode, scenarioTag, noiseSeed) {
  const rows = record.scoreboardMoneyFreeze || [];
  if (!rows.length) return [];
  const seedBase = `${noiseSeed}|${record.__demo}|${record.__povId}|${record.round}|${scenarioTag}`;
  const observations = rows.map((row, index) => ({
    type: 'scoreboardRow',
    moment: 'freeze_end',
    playerId: row.steamid || undefined,
    name: row.name || undefined,
    side: row.side,
    money: Math.round(noisy(row.moneyPostBuy ?? 0, 250, 0.04, 600, `${seedBase}|p${row.steamid || index}`)),
    equipmentValue: Math.round(noisy(row.equipmentValue ?? 0, 200, 0.04, 400, `${seedBase}|e${row.steamid || index}`)),
    source: 'vision',
    confidence: 0.85
  }));
  return [{
    batchId: `${record.__sid}-money-r${record.round}`,
    round: record.round,
    moment: 'freeze_end',
    observedAtMs: 1766656000000 + record.round * 1000 + 200,
    source: 'vision',
    channel: 'scoreboard_money',
    confidence: 0.85,
    observations
  }];
}

function writeSession(sessionsDir, sessionId, records, observationLines) {
  const dir = path.join(sessionsDir, 'sessions', sessionId);
  fs.mkdirSync(dir, { recursive: true });
  const entries = buildPayloadEntries(records);
  const meta = {
    format: 0,
    sessionId,
    mapName: records[0]?.publicBefore?.map || 'de_dust2',
    mode: 'competitive',
    createdAtMs: 1766656000000,
    updatedAtMs: 1766656000000 + entries.length * 1000,
    lastPayloadAtMs: 1766656000000 + entries.length * 1000,
    payloadCount: entries.length,
    roundsSeen: records.length,
    localSteamId: records[0]?.pov?.steamid || null,
    side: records[0]?.publicBefore?.localPlayer?.side || null,
    endedAtMs: 1766656000000 + entries.length * 1000 + 1000,
    rulesetVersion: 'cs2-2025.12',
    engineVersion: '0.1.0'
  };
  fs.writeFileSync(path.join(dir, 'meta.json'), JSON.stringify(meta, null, 2) + '\n');
  fs.writeFileSync(path.join(dir, 'payloads.ndjson'), entries.map(e => JSON.stringify(e)).join('\n') + '\n');
  fs.writeFileSync(path.join(dir, 'overrides.json'), '{}\n');
  fs.writeFileSync(path.join(dir, 'observations.ndjson'), observationLines.map(o => JSON.stringify(o)).join('\n') + (observationLines.length ? '\n' : ''));
}

function engineClient(enginePath, sessionsDir) {
  const child = spawn(enginePath, ['--data-dir', sessionsDir, '--port', '0', '--no-auth', '--stdio'], {
    stdio: ['pipe', 'pipe', 'pipe']
  });
  let stderr = '';
  child.stderr.on('data', chunk => { stderr += chunk.toString(); });
  const rl = readline.createInterface({ input: child.stdout });
  let nextId = 1;
  const pending = new Map();
  rl.on('line', line => {
    if (!line.trim()) return;
    let msg;
    try { msg = JSON.parse(line); } catch (err) {
      for (const { reject } of pending.values()) reject(new Error(`non-JSON engine output: ${line}`));
      pending.clear();
      return;
    }
    if (msg.id != null && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.ok) resolve(msg.result);
      else reject(new Error(`${msg.error?.code}: ${msg.error?.message}`));
    }
  });
  child.on('exit', code => {
    for (const { reject } of pending.values()) reject(new Error(`engine exited ${code}: ${stderr.slice(0, 500)}`));
    pending.clear();
  });
  return {
    request(method, params) {
      const id = nextId++;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        child.stdin.write(JSON.stringify({ id, method, params }) + '\n');
      });
    },
    async close() {
      try { await this.request('shutdown', {}); } catch { /* ignore */ }
      child.stdin.end();
      await new Promise(resolve => child.once('exit', resolve));
    }
  };
}

const SCENARIO_DEFS = {
  prior_only_static: { kind: 'base', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'none' }, observationMode: 'none', priorSource: 'static_bucket', priors: [] },
  prior_only_prefix: { kind: 'base', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'prefix' }, observationMode: 'none', priorSource: 'causal_prefix_rules', priors: [] },
  sparse_ledger_none: { kind: 'sparse', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'none' }, observationMode: 'player', priorSource: 'static_bucket', priors: [] },
  sparse_ledger_prefix: { kind: 'sparse', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'prefix' }, observationMode: 'player', priorSource: 'causal_prefix_rules', priors: [] },
  dense_ledger_none: { kind: 'dense', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'none' }, observationMode: 'player', priorSource: 'static_bucket', priors: [] },
  dense_ledger_prefix: { kind: 'dense', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'prefix' }, observationMode: 'player', priorSource: 'causal_prefix_rules', priors: [] },
  sparse_team_prefix: { kind: 'team_sparse', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'prefix' }, observationMode: 'team_caller', priorSource: 'causal_prefix_rules', priors: [] },
  dense_team_prefix: { kind: 'team_dense', options: { useRawSnapshots: false, useLedgerObservations: true, includeManualObservations: false, causalPrior: 'prefix' }, observationMode: 'team_caller', priorSource: 'causal_prefix_rules', priors: [] }
};

function teamCallerObservations(groupRecords, side, dense, scenarioName, noiseSeed) {
  const observations = [];
  for (const record of [...groupRecords].sort((a, b) => a.round - b.round)) {
    if (!dense && record.round % 3 !== 0) continue;
    const rows = (record.scoreboardMoneyFreeze || []).filter(r => r.side === side);
    if (rows.length < 5) continue;
    const truth = rows.reduce((sum, r) => sum + Number(r.moneyPostBuy || 0), 0);
    const value = noisy(truth, 450, 0.04, 1500, `${noiseSeed}|${record.__demo}|${record.__povId}|${record.round}|${side}|${scenarioName}`);
    observations.push({ round: record.round, teamPostBuy: value, teamSigma: 450 });
  }
  return observations;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/economy-foundation/evaluate_session_smoothing.mjs [--ground-truth-dir dir] [--observables file] [--sessions-dir dir] [--out-dir dir] [--engine path] [--scenarios a,b]');
    return;
  }
  const scenarioNames = args.scenarios.split(',').map(s => s.trim()).filter(Boolean);
  for (const name of scenarioNames) {
    if (!SCENARIO_DEFS[name]) throw new Error(`unknown scenario ${name}`);
  }
  const obsLines = fs.readFileSync(args.observables, 'utf8').split('\n').filter(l => l.trim()).map(l => JSON.parse(l));
  const groups = new Map();
  for (const record of obsLines) {
    const key = `${record.demo}|${record.pov.steamid}`;
    if (!groups.has(key)) groups.set(key, { demo: record.demo, pov: record.pov, records: [] });
    groups.get(key).records.push(record);
  }
  const sortedGroups = [...groups.values()].sort((a, b) => (a.demo + a.pov.steamid).localeCompare(b.demo + b.pov.steamid));
  fs.rmSync(args.sessionsDir, { recursive: true, force: true });
  fs.rmSync(args.outDir, { recursive: true, force: true });
  fs.mkdirSync(args.sessionsDir, { recursive: true });
  fs.mkdirSync(args.outDir, { recursive: true });

  const sessionInfo = new Map(); // key|kind -> {sessionId, records, group}
  for (const group of sortedGroups) {
    const records = [...group.records].sort((a, b) => a.round - b.round);
    for (const record of records) {
      record.__demo = group.demo;
      record.__povId = group.pov.steamid;
      record.__sid = sanitize(`${group.demo}-${group.pov.steamid.slice(-6)}`);
    }
    const baseId = sanitize(`iter5-${group.demo}-${group.pov.steamid.slice(-6)}`);
    const build = (kind) => {
      const sessionId = `${baseId}-${kind}`;
      const recordsForWrite = records.map(r => ({ ...r, __sid: sessionId }));
      let obs = [];
      for (const record of recordsForWrite) {
        obs.push(...eventBatches(record));
        if (kind === 'dense') obs.push(...moneyBatches(record, kind, kind, args.noiseSeed));
        if (kind === 'sparse' && record.round % 3 === 0) obs.push(...moneyBatches(record, kind, kind, args.noiseSeed));
      }
      writeSession(args.sessionsDir, sessionId, recordsForWrite, obs);
      sessionInfo.set(`${group.demo}|${group.pov.steamid}|${kind}`, { sessionId, records, group });
    };
    build('base');
    build('sparse');
    build('dense');
  }

  const clients = engineClient(args.engine, args.sessionsDir);
  const writers = new Map();
  for (const name of scenarioNames) {
    writers.set(name, fs.createWriteStream(path.join(args.outDir, `${name}.jsonl`)));
  }
  const counts = Object.fromEntries(scenarioNames.map(n => [n, 0]));
  try {
    for (const group of sortedGroups) {
      const records = [...group.records].sort((a, b) => a.round - b.round);
      for (const record of records) {
        record.__demo = group.demo;
        record.__povId = group.pov.steamid;
      }
      const byRound = new Map(records.map(r => [r.round, r]));
      for (const name of scenarioNames) {
        const def = SCENARIO_DEFS[name];
        const kind = def.kind === 'team_sparse' || def.kind === 'team_dense' ? 'base' : def.kind;
        const info = sessionInfo.get(`${group.demo}|${group.pov.steamid}|${kind}`);
        const denseTeam = def.kind === 'team_dense';
        for (const side of ['CT', 'T']) {
          const params = {
            sessionId: info.sessionId,
            side,
            config: {
              playerParticles: args.playerParticles,
              playerTrajectories: args.playerTrajectories,
              useIntervalCalibration: true
            },
            options: def.options
          };
          if (def.observationMode === 'team_caller') {
            params.observations = teamCallerObservations(records, side, denseTeam, name, args.noiseSeed);
          }
          const result = await clients.request('session.smooth', params);
          const byRoundOut = new Map(result.rounds.map(r => [r.round, r]));
          for (const record of records) {
            if (sideKey(record.enemySide) !== side) continue;
            const row = byRoundOut.get(record.round);
            if (!row) continue;
            const targets = {
              team_pre_buy_money: band(row.preBuyMoney),
              team_post_buy_money: band(row.postBuyMoney),
              team_spent: band(row.spent),
              team_end_cash: band(row.endCash)
            };
            if (Array.isArray(row.players) && row.players.length) {
              const players = {};
              row.players.forEach((player, index) => {
                const key = player.playerId || player.name || `slot-${index}`;
                players[key] = {
                  pre_buy_money: band(player.preBuyMoney),
                  post_buy_money: band(player.postBuyMoney),
                  spent: band(player.spent),
                  end_cash: band(player.endCash),
                  unknownSlot: Boolean(player.unknownSlot)
                };
              });
              targets.players = players;
            }
            const out = {
              demo: group.demo,
              pov: group.pov.steamid,
              round: row.round,
              side: sideKey(record.enemySide),
              phase: 'post_match',
              targets,
              method: result.method,
              version: result.version,
              postMatch: true,
              causal: false,
              playerMode: Boolean(result.playerMode),
              exactPlayerCaps: Boolean(result.exactPlayerCaps),
              evidenceClass: row.evidenceClass,
              statePrior: Boolean(row.statePrior),
              teamIncome: row.teamIncome,
              observationMode: def.observationMode,
              priorSource: def.priorSource,
              scenario: name
            };
            writers.get(name).write(JSON.stringify(out) + '\n');
            counts[name] += 1;
          }
        }
      }
    }
  } finally {
    await clients.close();
    for (const writer of writers.values()) await new Promise(resolve => writer.end(resolve));
  }
  console.log(JSON.stringify({ outDir: args.outDir, sessionsDir: args.sessionsDir, counts }, null, 2));
}

main().catch(err => {
  console.error(err.stack || String(err));
  process.exit(1);
});
