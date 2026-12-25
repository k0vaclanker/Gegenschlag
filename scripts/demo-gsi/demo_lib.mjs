// Shared demo parsing/timeline helpers for demo->GSI reconstruction and
// offline enemy-economy ground-truth extraction.
//
// Uses DemoLab's native @laihoe/demoparser2 wrapper from a local read-only
// DemoLab checkout (default: sibling ../demo_lab, or DEMOLAB_DIR / --demolab).
// Real demos and generated outputs stay local/gitignored; nothing here is used
// as live input.

import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(__dirname, '..', '..');

export const TEAM_FROM_NUM = { 2: 'T', 3: 'CT' };

export function resolveDemolabDir(explicit) {
  const candidates = [
    explicit,
    process.env.DEMOLAB_DIR,
    path.resolve(REPO_ROOT, '..', 'demo_lab'),
    '/home/k0valik/projects/demo_lab'
  ].filter(Boolean);
  for (const dir of candidates) {
    const parserPath = path.join(dir, 'src', 'lib', 'parser.js');
    if (fs.existsSync(parserPath)) return path.resolve(dir);
  }
  throw new Error(
    `DemoLab checkout not found. Pass --demolab <dir> or set DEMOLAB_DIR (tried: ${candidates.join(', ')})`
  );
}

export function loadDemoParser(demolabDir) {
  const dir = resolveDemolabDir(demolabDir);
  const parserPath = path.join(dir, 'src', 'lib', 'parser.js');
  const parser = require(parserPath);
  return { parser, demolabDir: dir, parserSource: parser.source || 'unknown' };
}

// Canonical display item names (as produced by DemoLab demo ticks) -> GSI
// weapon_* keys/types. Unknown names return null and are reported in warnings.
export const ITEM_TO_GSI = {
  'Glock-18': { name: 'weapon_glock', type: 'Pistol', ammo: true },
  'USP-S': { name: 'weapon_usp_silencer', type: 'Pistol', ammo: true },
  'P2000': { name: 'weapon_hkp2000', type: 'Pistol', ammo: true },
  'Dual Berettas': { name: 'weapon_elite', type: 'Pistol', ammo: true },
  'P250': { name: 'weapon_p250', type: 'Pistol', ammo: true },
  'Tec-9': { name: 'weapon_tec9', type: 'Pistol', ammo: true },
  'Five-SeveN': { name: 'weapon_fiveseven', type: 'Pistol', ammo: true },
  'CZ75-Auto': { name: 'weapon_cz75a', type: 'Pistol', ammo: true },
  'Desert Eagle': { name: 'weapon_deagle', type: 'Pistol', ammo: true },
  'R8 Revolver': { name: 'weapon_revolver', type: 'Pistol', ammo: true },
  'MP9': { name: 'weapon_mp9', type: 'Submachine Gun', ammo: true },
  'MAC-10': { name: 'weapon_mac10', type: 'Submachine Gun', ammo: true },
  'MP7': { name: 'weapon_mp7', type: 'Submachine Gun', ammo: true },
  'MP5-SD': { name: 'weapon_mp5sd', type: 'Submachine Gun', ammo: true },
  'UMP-45': { name: 'weapon_ump45', type: 'Submachine Gun', ammo: true },
  'P90': { name: 'weapon_p90', type: 'Submachine Gun', ammo: true },
  'PP-Bizon': { name: 'weapon_bizon', type: 'Submachine Gun', ammo: true },
  'Galil AR': { name: 'weapon_galilar', type: 'Rifle', ammo: true },
  'FAMAS': { name: 'weapon_famas', type: 'Rifle', ammo: true },
  'AK-47': { name: 'weapon_ak47', type: 'Rifle', ammo: true },
  'M4A1-S': { name: 'weapon_m4a1_silencer', type: 'Rifle', ammo: true },
  'M4A4': { name: 'weapon_m4a1', type: 'Rifle', ammo: true },
  'SSG 08': { name: 'weapon_ssg08', type: 'SniperRifle', ammo: true },
  'SG 553': { name: 'weapon_sg556', type: 'Rifle', ammo: true },
  'AUG': { name: 'weapon_aug', type: 'Rifle', ammo: true },
  'AWP': { name: 'weapon_awp', type: 'SniperRifle', ammo: true },
  'G3SG1': { name: 'weapon_g3sg1', type: 'SniperRifle', ammo: true },
  'SCAR-20': { name: 'weapon_scar20', type: 'SniperRifle', ammo: true },
  'Nova': { name: 'weapon_nova', type: 'Shotgun', ammo: true },
  'XM1014': { name: 'weapon_xm1014', type: 'Shotgun', ammo: true },
  'MAG-7': { name: 'weapon_mag7', type: 'Shotgun', ammo: true },
  'Sawed-Off': { name: 'weapon_sawedoff', type: 'Shotgun', ammo: true },
  'Negev': { name: 'weapon_negev', type: 'Machine Gun', ammo: true },
  'M249': { name: 'weapon_m249', type: 'Machine Gun', ammo: true },
  'High Explosive Grenade': { name: 'weapon_hegrenade', type: 'Grenade', ammo: false },
  'Flashbang': { name: 'weapon_flashbang', type: 'Grenade', ammo: false },
  'Smoke Grenade': { name: 'weapon_smokegrenade', type: 'Grenade', ammo: false },
  'Molotov': { name: 'weapon_molotov', type: 'Grenade', ammo: false },
  'Incendiary Grenade': { name: 'weapon_incgrenade', type: 'Grenade', ammo: false },
  'Decoy Grenade': { name: 'weapon_decoy', type: 'Grenade', ammo: false },
  'Zeus x27': { name: 'weapon_taser', type: 'StackableItem', ammo: true },
  'C4 Explosive': { name: 'weapon_c4', type: 'C4', ammo: false }
};

const KNIFE_RE = /knife|bayonet|karambit|daggers|talon|m9|skeleton|stiletto|ursus|nomad|paracord|survival|huntsman|falchion|bowie|butterfly|shadow/i;

export function toGsiWeapon(item, team) {
  if (!item) return null;
  if (KNIFE_RE.test(item)) {
    return { name: team === 'T' ? 'weapon_knife_t' : 'weapon_knife', type: 'Knife', ammo: false, active: false };
  }
  const mapped = ITEM_TO_GSI[item];
  if (mapped) return { ...mapped };
  return null;
}

export function isHalfStartRound(round) {
  return round === 1 || round === 13 || (round >= 25 && (round - 25) % 3 === 0);
}

export function startMoneyForRound(round) {
  if (round === 1 || round === 13) return 800;
  if (round >= 25 && (round - 25) % 3 === 0) return 12500;
  return null;
}

// Validated loss-bonus tracker (matches gegenschlag-core::rules::LossBonusTracker).
export function createLossTracker() {
  return {
    ct: { lastPaid: null, consecutiveWins: 0 },
    t: { lastPaid: null, consecutiveWins: 0 }
  };
}

function previewLoss(state, halfStart) {
  if (halfStart) return 1900;
  if (state.lastPaid == null) return 1400;
  if (state.consecutiveWins === 0) return Math.min(3400, state.lastPaid + 500);
  return Math.max(1400, state.lastPaid - 500 * state.consecutiveWins);
}

export function recordLossRound(tracker, roundNumber, winner) {
  const halfReset = isHalfStartRound(roundNumber);
  if (halfReset) {
    tracker.ct = { lastPaid: null, consecutiveWins: 0 };
    tracker.t = { lastPaid: null, consecutiveWins: 0 };
  }
  let ctLossPaid = null;
  let tLossPaid = null;
  if (winner === 'CT') {
    tracker.ct.consecutiveWins += 1;
    const paid = previewLoss(tracker.t, halfReset);
    tracker.t.lastPaid = paid;
    tracker.t.consecutiveWins = 0;
    tLossPaid = paid;
  } else {
    tracker.t.consecutiveWins += 1;
    const paid = previewLoss(tracker.ct, halfReset);
    tracker.ct.lastPaid = paid;
    tracker.ct.consecutiveWins = 0;
    ctLossPaid = paid;
  }
  return { halfReset, ctLossPaid, tLossPaid };
}

export function cloneLossTracker(tracker) {
  return {
    ct: { ...tracker.ct },
    t: { ...tracker.t }
  };
}

function roundWinString(winner, reason) {
  if (winner === 'CT') {
    if (reason === 'bomb_defused') return 'ct_win_defuse';
    if (reason === 'time_ran_out') return 'ct_win_time';
    return 'ct_win_elimination';
  }
  if (reason === 'bomb_exploded') return 't_win_explode';
  if (reason === 'time_ran_out') return 't_win_time';
  return 't_win_elimination';
}

const EVENTS = [
  'player_death',
  'player_hurt',
  'round_start',
  'round_freeze_end',
  'round_end',
  'begin_new_match',
  'bomb_planted',
  'bomb_defused',
  'bomb_exploded',
  'bomb_begindefuse',
  'bomb_abortdefuse',
  'bomb_dropped',
  'bomb_pickup'
];

const TICK_FIELDS = [
  'balance',
  'cash_spent_this_round',
  'current_equip_value',
  'armor_value',
  'has_helmet',
  'has_defuser',
  'inventory',
  'is_alive',
  'team_num',
  'health',
  'user_id'
];

const sid = s => (s && s !== '0' ? String(s) : null);

/**
 * Parse a demo into rounds, kills, bomb events, rosters and sampled tick rows.
 *
 * Options:
 *  - tickrate: default 64 (CS2 GOTV demos in the corpus; override if needed)
 *  - sampleIntervalTicks: periodic live sample spacing (0 = boundary/event ticks only)
 *  - extraTicks: extra tick numbers to sample
 */
export function loadDemoModel(demoPath, parser, options = {}) {
  const tickrate = options.tickrate || 64;
  const sampleIntervalTicks = options.sampleIntervalTicks || 0;
  const header = parser.parseHeader(demoPath);
  const mapName = header.map_name || null;
  const rawEvents = parser.parseEvents(demoPath, EVENTS, ['team_num'], ['is_warmup_period']);
  const matchStart = Math.max(
    0,
    ...rawEvents.filter(e => e.event_name === 'begin_new_match').map(e => e.tick)
  );
  const live = rawEvents
    .filter(e => !e.is_warmup_period && e.tick >= matchStart)
    .sort((a, b) => a.tick - b.tick);
  const of = name => live.filter(e => e.event_name === name);

  const starts = of('round_start').map(e => e.tick);
  if (!starts.length || starts[0] > (of('round_freeze_end')[0]?.tick ?? Infinity)) {
    starts.unshift(matchStart);
  }
  const freezeEnds = of('round_freeze_end');
  const roundEnds = of('round_end');
  const rounds = [];
  for (let i = 0; i < starts.length; i++) {
    const startTick = starts[i];
    const nextStartTick = starts[i + 1] ?? Infinity;
    const end = roundEnds.find(e => e.tick >= startTick && e.tick < nextStartTick);
    const freeze = freezeEnds.find(e => e.tick >= startTick && e.tick < nextStartTick);
    if (!end || !freeze) continue;
    rounds.push({
      num: rounds.length + 1,
      startTick,
      freezeEndTick: freeze.tick,
      endTick: end.tick,
      nextStartTick: Number.isFinite(nextStartTick) ? nextStartTick : null,
      winner: end.winner,
      reason: end.reason
    });
  }

  const roundOf = tick => {
    for (let i = rounds.length - 1; i >= 0; i--) {
      if (tick >= rounds[i].startTick) {
        return tick < (rounds[i].nextStartTick ?? Infinity) ? rounds[i].num : null;
      }
    }
    return null;
  };

  const kills = of('player_death')
    .map(e => {
      const attacker = sid(e.attacker_steamid);
      const victim = sid(e.user_steamid);
      const attackerTeam = TEAM_FROM_NUM[e.attacker_team_num] || null;
      const victimTeam = TEAM_FROM_NUM[e.user_team_num] || null;
      return {
        tick: e.tick,
        round: roundOf(e.tick),
        attacker,
        attackerName: e.attacker_name || null,
        attackerTeam,
        victim,
        victimName: e.user_name || null,
        victimTeam,
        assister: sid(e.assister_steamid),
        assisterName: e.assister_name || null,
        assisterTeam: TEAM_FROM_NUM[e.assister_team_num] || null,
        flashAssist: !!e.assistedflash,
        weapon: e.weapon || null,
        headshot: !!e.headshot,
        teamkill: !!(attacker && victim && attackerTeam && victimTeam && attacker !== victim && attackerTeam === victimTeam),
        suicide: !!(attacker && victim && attacker === victim)
      };
    })
    .filter(k => k.round !== null);

  const bombEvents = live
    .filter(e => e.event_name.startsWith('bomb_'))
    .map(e => ({
      tick: e.tick,
      round: roundOf(e.tick),
      type: e.event_name.slice(5),
      player: sid(e.user_steamid),
      team: TEAM_FROM_NUM[e.user_team_num] || null,
      site: e.site ?? null,
      hasKit: e.haskit == null ? null : !!e.haskit
    }))
    .filter(b => b.round !== null);

  const hurt = of('player_hurt').map(e => ({
    tick: e.tick,
    round: roundOf(e.tick),
    attacker: sid(e.attacker_steamid),
    attackerTeam: TEAM_FROM_NUM[e.attacker_team_num] || null,
    victim: sid(e.user_steamid),
    victimTeam: TEAM_FROM_NUM[e.user_team_num] || null,
    weapon: e.weapon || null,
    dmgHealth: e.dmg_health || 0
  })).filter(h => h.round !== null);

  // Sample ticks for parsing.
  const tickSet = new Set();
  for (const r of rounds) {
    tickSet.add(r.startTick);
    tickSet.add(r.freezeEndTick);
    tickSet.add(Math.max(1, r.endTick - 1));
    tickSet.add(r.endTick);
    if (sampleIntervalTicks > 0) {
      for (let t = r.freezeEndTick; t <= r.endTick; t += sampleIntervalTicks) tickSet.add(t);
    }
  }
  for (const k of kills) tickSet.add(k.tick);
  for (const b of bombEvents) tickSet.add(b.tick);
  for (const t of options.extraTicks || []) tickSet.add(t);
  const tickList = [...tickSet].filter(t => Number.isFinite(t) && t >= 0).sort((a, b) => a - b);

  const rowsByTick = new Map();
  const parsed = parser.parseTicks(demoPath, TICK_FIELDS, tickList);
  for (const row of parsed) {
    const id = sid(row.steamid);
    const team = TEAM_FROM_NUM[row.team_num];
    if (!id || !team) continue;
    if (!rowsByTick.has(row.tick)) rowsByTick.set(row.tick, new Map());
    rowsByTick.get(row.tick).set(id, {
      steamid: id,
      name: row.name || null,
      team,
      teamNum: row.team_num,
      userId: row.user_id ?? null,
      balance: row.balance ?? 0,
      cashSpent: row.cash_spent_this_round ?? 0,
      equipValue: row.current_equip_value ?? 0,
      armorValue: row.armor_value ?? 0,
      hasHelmet: !!row.has_helmet,
      hasDefuser: !!row.has_defuser,
      inventory: Array.isArray(row.inventory) ? row.inventory.filter(Boolean) : [],
      alive: !!row.is_alive,
      health: row.health ?? 0
    });
  }

  // Per-round roster (freeze-end tick; fallback start/end).
  const roundRosters = {};
  const observerSlots = {};
  for (const r of rounds) {
    const rows =
      rowsByTick.get(r.freezeEndTick) ||
      rowsByTick.get(r.startTick) ||
      rowsByTick.get(r.endTick) ||
      new Map();
    const roster = {};
    for (const [id, row] of rows.entries()) {
      roster[id] = { steamid: id, name: row.name, team: row.team, userId: row.userId };
    }
    roundRosters[r.num] = roster;
    const ordered = Object.values(roster).sort((a, b) => {
      if (a.team !== b.team) return a.team === 'CT' ? -1 : 1;
      return String(a.steamid).localeCompare(String(b.steamid));
    });
    observerSlots[r.num] = Object.fromEntries(ordered.map((p, idx) => [p.steamid, idx]));
  }
  // Fallback enrich missing teams on kills/bombs from roster.
  for (const k of kills) {
    const roster = roundRosters[k.round] || {};
    if (!k.attackerTeam && k.attacker) k.attackerTeam = roster[k.attacker]?.team || null;
    if (!k.victimTeam && k.victim) k.victimTeam = roster[k.victim]?.team || null;
    if (!k.assisterTeam && k.assister) k.assisterTeam = roster[k.assister]?.team || null;
  }
  for (const b of bombEvents) {
    const roster = roundRosters[b.round] || {};
    if (!b.team && b.player) b.team = roster[b.player]?.team || null;
  }

  // Player manifest.
  const players = new Map();
  for (const r of rounds) {
    for (const p of Object.values(roundRosters[r.num] || {})) {
      if (!players.has(p.steamid)) {
        players.set(p.steamid, { steamid: p.steamid, name: p.name, aliases: new Set([p.name].filter(Boolean)) });
      } else if (p.name) {
        players.get(p.steamid).aliases.add(p.name);
      }
    }
  }
  for (const p of parser.parsePlayerInfo(demoPath) || []) {
    const id = sid(p.steamid);
    if (!id || !TEAM_FROM_NUM[p.team_number]) continue;
    if (!players.has(id)) players.set(id, { steamid: id, name: p.name || id, aliases: new Set([p.name].filter(Boolean)) });
    else if (p.name) players.get(id).aliases.add(p.name);
  }

  const progression = buildProgression(rounds, kills, bombEvents);

  return {
    demoPath,
    demoName: path.basename(demoPath),
    header,
    mapName,
    tickrate,
    patchVersion: header.patch_version || null,
    rounds,
    roundRosters,
    observerSlots,
    kills,
    hurt,
    bombEvents,
    rowsByTick,
    progression,
    players: [...players.values()].map(p => ({ ...p, aliases: [...p.aliases] })),
    matchStart,
    rawEventCounts: rawEvents.reduce((acc, e) => {
      acc[e.event_name] = (acc[e.event_name] || 0) + 1;
      return acc;
    }, {})
  };
}

export function roundKillsFor(model, round, playerId) {
  return model.kills.filter(k => k.round === round && k.attacker === playerId && !k.teamkill && !k.suicide);
}

export function roundDamageFor(model, round, playerId) {
  return model.hurt
    .filter(h => h.round === round && h.attacker === playerId)
    .reduce((sum, h) => sum + (h.dmgHealth || 0), 0);
}

// Build per-round before/after score, loss streak, loss-bonus tracker and
// round_wins history (validated rules; used for GSI payloads and ground truth).
export function buildProgression(rounds, kills, bombEvents) {
  const out = new Map();
  let score = { CT: 0, T: 0 };
  let streak = { CT: 0, T: 0 };
  const tracker = createLossTracker();
  const roundWins = {};
  for (let i = 0; i < rounds.length; i++) {
    const r = rounds[i];
    const bombRound = bombEvents.filter(b => b.round === r.num);
    const plantedEv = bombRound.find(b => b.type === 'planted');
    const defusedEv = bombRound.find(b => b.type === 'defused');
    const explodedEv = bombRound.find(b => b.type === 'exploded');
    const planted = !!plantedEv;
    const defused = !!defusedEv;
    const exploded = !!explodedEv;
    const killsRound = kills.filter(k => k.round === r.num);
    const tDeaths = new Set();
    for (const k of killsRound) {
      if (k.victimTeam === 'T') tDeaths.add(k.victim);
    }
    const before = {
      score: { ...score },
      streak: { ...streak },
      lossTracker: cloneLossTracker(tracker),
      roundWins: { ...roundWins }
    };
    // Half start resets loss streaks displayed by GSI and loss-bonus state;
    // `recordLossRound` itself also resets the tracker on half starts.
    if (isHalfStartRound(r.num)) {
      streak = { CT: 0, T: 0 };
      before.streak = { ...streak };
    }
    const update = recordLossRound(tracker, r.num, r.winner);
    if (r.winner === 'CT') {
      score.CT += 1;
      streak.CT = 0;
      streak.T += 1;
    } else {
      score.T += 1;
      streak.T = 0;
      streak.CT += 1;
    }
    roundWins[String(r.num)] = roundWinString(r.winner, r.reason);
    const after = {
      score: { ...score },
      streak: { ...streak },
      lossTracker: cloneLossTracker(tracker),
      roundWins: { ...roundWins }
    };
    out.set(r.num, {
      round: r.num,
      halfStart: isHalfStartRound(r.num),
      overtime: r.num >= 25,
      winner: r.winner,
      reason: r.reason,
      planted,
      defused,
      exploded,
      plantedEvent: plantedEv || null,
      defusedEvent: defusedEv || null,
      explodedEvent: explodedEv || null,
      plantTick: plantedEv ? plantedEv.tick : null,
      defuseTick: defusedEv ? defusedEv.tick : null,
      explodeTick: explodedEv ? explodedEv.tick : null,
      planter: plantedEv?.player || null,
      defuser: defusedEv?.player || null,
      bombSite: plantedEv?.site ?? null,
      tDeaths: [...tDeaths],
      tDeathsCount: tDeaths.size,
      kills: killsRound,
      lossBonus: update,
      before,
      after
    });
  }
  return out;
}
