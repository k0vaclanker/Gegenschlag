#!/usr/bin/env node
// Reconstruct a deterministic stream of live-player CS2 GSI payloads from a
// demo and local-player POV. Default output requests only what Gegenschlag's
// live cfg asks for (provider, map/map_round_wins, round, player_*); it never
// injects enemy/observer gamestate (no allplayers/bomb/positions).
//
// Usage:
//   node scripts/demo-gsi/demo_to_gsi.mjs \
//     --demo /home/k0valik/projects/demo_lab/demos/<file>.dem \
//     --pov <steamid|name> --out eval/demo-gsi/x.jsonl --summary eval/demo-gsi/x.summary.json
//
// Real demos/outputs stay local/gitignored (they contain real player IDs).

import fs from 'node:fs';
import path from 'node:path';
import {
  loadDemoParser,
  loadDemoModel,
  resolveDemolabDir,
  toGsiWeapon,
  isHalfStartRound,
  startMoneyForRound,
  roundKillsFor,
  roundDamageFor
} from './demo_lib.mjs';

const AMMO = {
  weapon_glock: [20, 20, 120],
  weapon_usp_silencer: [12, 12, 24],
  weapon_hkp2000: [13, 13, 52],
  weapon_elite: [30, 30, 120],
  weapon_p250: [13, 13, 26],
  weapon_tec9: [18, 18, 90],
  weapon_fiveseven: [20, 20, 100],
  weapon_cz75a: [12, 12, 12],
  weapon_deagle: [7, 7, 35],
  weapon_revolver: [8, 8, 24],
  weapon_mp9: [30, 30, 120],
  weapon_mac10: [30, 30, 100],
  weapon_mp7: [30, 30, 120],
  weapon_mp5sd: [30, 30, 120],
  weapon_ump45: [25, 25, 100],
  weapon_p90: [50, 50, 100],
  weapon_bizon: [64, 64, 120],
  weapon_galilar: [35, 35, 90],
  weapon_famas: [25, 25, 90],
  weapon_ak47: [30, 30, 90],
  weapon_m4a1_silencer: [20, 20, 80],
  weapon_m4a1: [30, 30, 90],
  weapon_ssg08: [10, 10, 90],
  weapon_sg556: [30, 30, 90],
  weapon_aug: [30, 30, 90],
  weapon_awp: [5, 5, 30],
  weapon_g3sg1: [20, 20, 90],
  weapon_scar20: [20, 20, 90],
  weapon_nova: [8, 8, 32],
  weapon_xm1014: [7, 7, 32],
  weapon_mag7: [5, 5, 32],
  weapon_sawedoff: [7, 7, 32],
  weapon_negev: [150, 150, 200],
  weapon_m249: [100, 100, 200],
  weapon_taser: [1, 1, 0]
};

function parseArgs(argv) {
  const args = {
    spectate: 'teammate',
    intervalSeconds: 1,
    tickrate: 64,
    baseTimestamp: 1766656000,
    gameover: true,
    roundWins: true
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--demo') args.demo = next();
    else if (a === '--pov') args.pov = next();
    else if (a === '--out') args.out = next();
    else if (a === '--summary') args.summary = next();
    else if (a === '--demolab') args.demolab = next();
    else if (a === '--spectate') args.spectate = next();
    else if (a === '--interval-seconds') args.intervalSeconds = Number(next());
    else if (a === '--tickrate') args.tickrate = Number(next());
    else if (a === '--base-timestamp') args.baseTimestamp = Number(next());
    else if (a === '--no-gameover') args.gameover = false;
    else if (a === '--no-round-wins') args.roundWins = false;
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

function usage() {
  return `Usage: node scripts/demo-gsi/demo_to_gsi.mjs --demo <file.dem> --pov <steamid|name> --out <stream.jsonl> [--summary <summary.json>] [options]

Options:
  --demolab <dir>          DemoLab checkout (default: env DEMOLAB_DIR or ../demo_lab)
  --spectate teammate|none When local is dead, show an alive teammate block with spectarget (default teammate) or keep local dead block
  --interval-seconds <n>   Live periodic sample spacing (0 = only boundary/event ticks; default 1)
  --tickrate <n>           Demo tickrate assumption (default 64; DemoLab parser does not expose it)
  --base-timestamp <sec>   Deterministic provider.timestamp base (default 1766656000)
  --no-gameover            Do not append the final map.phase=gameover payload
  --no-round-wins          Omit map.round_wins (old GGSC cfg did not request map_round_wins)
`;
}

function resolvePov(model, povArg) {
  if (!povArg) {
    const first = [...model.players].sort((a, b) => String(a.steamid).localeCompare(String(b.steamid)))[0];
    if (!first) throw new Error('no players found in demo');
    return first;
  }
  const needle = povArg.trim().toLowerCase();
  const found = model.players.find(
    p =>
      p.steamid === povArg.trim() ||
      (p.name || '').toLowerCase() === needle ||
      p.aliases.some(a => (a || '').toLowerCase() === needle)
  );
  if (!found) {
    const list = model.players.map(p => `${p.steamid}:${p.name}`).join(', ');
    throw new Error(`POV '${povArg}' not found; players: ${list}`);
  }
  return found;
}

function weaponsForRow(row, team) {
  const warnings = [];
  if (!row || !row.alive || row.health <= 0) return { weapons: {}, warnings };
  const mapped = [];
  const seen = new Set();
  for (const item of row.inventory || []) {
    const gsi = toGsiWeapon(item, team);
    if (!gsi) {
      warnings.push(`unmapped inventory item: ${item}`);
      continue;
    }
    if (seen.has(gsi.name)) continue;
    seen.add(gsi.name);
    mapped.push(gsi);
  }
  if (!mapped.some(w => w.type === 'Knife')) {
    mapped.unshift({ name: team === 'T' ? 'weapon_knife_t' : 'weapon_knife', type: 'Knife', ammo: false });
  }
  // Knife first, then stable by mapped order; pick active weapon.
  const knifeIdx = mapped.findIndex(w => w.type === 'Knife');
  if (knifeIdx > 0) mapped.unshift(mapped.splice(knifeIdx, 1)[0]);
  const priority = w => {
    if (w.type === 'Knife') return 0;
    if (['Rifle', 'SniperRifle', 'Shotgun', 'Machine Gun', 'Submachine Gun'].includes(w.type)) return 1;
    if (w.type === 'Pistol') return 2;
    if (w.type === 'Grenade') return 3;
    if (w.type === 'C4') return 4;
    return 2;
  };
  let activeIdx = 0;
  for (let i = 0; i < mapped.length; i++) {
    if (priority(mapped[i]) > priority(mapped[activeIdx]) && mapped[i].type !== 'Grenade' && mapped[i].type !== 'C4') {
      activeIdx = i;
    }
  }
  // Prefer primary over knife/pistol; if no primary, prefer pistol over knife.
  const primaryIdx = mapped.findIndex(w => priority(w) === 1);
  const pistolIdx = mapped.findIndex(w => w.type === 'Pistol');
  activeIdx = primaryIdx >= 0 ? primaryIdx : pistolIdx >= 0 ? pistolIdx : 0;

  const weapons = {};
  mapped.forEach((w, idx) => {
    const entry = {
      name: w.name,
      paintkit: 'default',
      type: w.type,
      state: idx === activeIdx ? 'active' : 'holstered'
    };
    if (w.ammo) {
      const [clip, clipMax, reserve] = AMMO[w.name] || [30, 30, 90];
      entry.ammo_clip = clip;
      entry.ammo_clip_max = clipMax;
      entry.ammo_reserve = reserve;
    } else if (w.type === 'Grenade') {
      entry.ammo_reserve = 1;
    }
    weapons[`weapon_${idx}`] = entry;
  });
  return { weapons, warnings };
}

function cumulativeStats(model, playerId, tick) {
  let kills = 0;
  let assists = 0;
  let deaths = 0;
  for (const k of model.kills) {
    if (k.tick > tick) continue;
    if (k.attacker === playerId && !k.teamkill && !k.suicide) kills += 1;
    if (k.assister === playerId) assists += 1;
    if (k.victim === playerId) deaths += 1;
  }
  return { kills, assists, deaths, mvps: 0, score: kills * 2 + assists };
}

function roundKillStats(model, round, playerId, tick) {
  let kills = 0;
  let headshots = 0;
  for (const k of model.kills) {
    if (k.round !== round || k.tick > tick) continue;
    if (k.attacker === playerId && !k.teamkill && !k.suicide) {
      kills += 1;
      if (k.headshot) headshots += 1;
    }
  }
  const totaldmg = model.hurt
    .filter(h => h.round === round && h.attacker === playerId && h.tick <= tick)
    .reduce((s, h) => s + h.dmgHealth, 0);
  return { kills, headshots, totaldmg };
}

function bombStateAt(model, round, tick) {
  let state = null;
  for (const b of model.bombEvents) {
    if (b.round !== round || b.tick > tick) continue;
    if (b.type === 'planted') state = 'planted';
    else if (b.type === 'defused') state = 'defused';
    else if (b.type === 'exploded') state = 'exploded';
  }
  return state;
}

function buildPayload(opts) {
  const {
    model,
    pov,
    povArg,
    round,
    tick,
    rows,
    phase,
    shownId,
    watching,
    baseTimestamp,
    tickrate,
    roundWinsEnabled,
    warnings,
    isGameover
  } = opts;
  const prog = model.progression.get(round.num);
  const before = prog.before;
  const after = prog.after;
  const table = phase === 'over' || isGameover ? after : before;
  const row = rows.get(shownId) || rows.get(pov.steamid);
  if (!row) {
    warnings.push(`missing tick row for ${shownId} at tick ${tick} round ${round.num}`);
    return null;
  }
  const team = row.team;
  const slot = model.observerSlots[round.num]?.[shownId] ?? 0;
  const { weapons, warnings: weaponWarnings } = weaponsForRow(row, team);
  warnings.push(...weaponWarnings);
  const rk = roundKillStats(model, round.num, shownId, tick);
  const ms = cumulativeStats(model, shownId, tick);
  const state = {
    health: row.health,
    armor: row.armorValue,
    helmet: row.hasHelmet,
    defusekit: row.hasDefuser,
    flashed: 0,
    smoked: 0,
    burning: 0,
    money: row.balance,
    round_kills: rk.kills,
    round_killhs: rk.headshots,
    round_totaldmg: rk.totaldmg,
    equip_value: row.equipValue
  };
  const playerBlock = {
    steamid: row.steamid,
    name: row.name || row.steamid,
    observer_slot: slot,
    team,
    activity: 'playing',
    match_stats: ms,
    state,
    weapons
  };
  if (watching) playerBlock.spectarget = row.steamid;

  const roundBlock = { phase };
  if (isGameover || phase === 'over') roundBlock.win_team = round.winner;
  const bomb = bombStateAt(model, round.num, tick);
  if (bomb) roundBlock.bomb = bomb;

  const mapBlock = {
    mode: 'competitive',
    name: model.mapName,
    phase: isGameover ? 'gameover' : 'live',
    round: round.num,
    team_ct: {
      score: table.score.CT,
      consecutive_round_losses: table.streak.CT,
      timeouts_remaining: 4,
      matches_won_this_series: 0
    },
    team_t: {
      score: table.score.T,
      consecutive_round_losses: table.streak.T,
      timeouts_remaining: 4,
      matches_won_this_series: 0
    },
    num_matches_to_win_series: 0
  };
  if (roundWinsEnabled) mapBlock.round_wins = table.roundWins;

  const version = Number.parseInt(model.patchVersion || '', 10);
  const provider = {
    name: 'Counter-Strike 2',
    appid: 730,
    version: Number.isFinite(version) ? version : 14000,
    steamid: pov.steamid,
    timestamp: baseTimestamp + Math.floor((tick - model.tick0) / tickrate)
  };

  return {
    provider,
    map: mapBlock,
    round: roundBlock,
    player: playerBlock
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    process.stdout.write(usage());
    return;
  }
  if (!args.demo) throw new Error('--demo is required');
  if (!args.out) throw new Error('--out is required');
  if (!Number.isFinite(args.intervalSeconds) || args.intervalSeconds < 0) throw new Error('invalid --interval-seconds');
  const { parser, demolabDir, parserSource } = loadDemoParser(args.demolab);
  const sampleIntervalTicks = Math.round(args.intervalSeconds * args.tickrate);
  const model = loadDemoModel(args.demo, parser, {
    tickrate: args.tickrate,
    sampleIntervalTicks
  });
  if (!model.rounds.length) throw new Error('demo has no completed rounds');
  model.tick0 = model.rounds[0].startTick;
  const pov = resolvePov(model, args.pov);

  // Collect sample ticks: all ticks already parsed by loadDemoModel.
  const ticks = [...model.rowsByTick.keys()].sort((a, b) => a - b);
  const warnings = [];
  const payloads = [];
  const summary = {
    demo: model.demoName,
    map: model.mapName,
    patchVersion: model.patchVersion,
    tickrate: model.tickrate,
    parser: { source: parserSource, demolabDir },
    options: {
      spectate: args.spectate,
      intervalSeconds: args.intervalSeconds,
      baseTimestamp: args.baseTimestamp,
      roundWins: args.roundWins,
      gameover: args.gameover
    },
    pov: { steamid: pov.steamid, name: pov.name },
    counts: {
      payloads: 0,
      rounds: model.rounds.length,
      kills: model.kills.length,
      bombEvents: model.bombEvents.length,
      spectatingPayloads: 0,
      localDeadPayloads: 0,
      phases: {},
      bombStates: {},
      topLevelSections: {},
      scoreboardLike: 0
    },
    weaponNames: {},
    roundCounts: {},
    warnings: []
  };

  const roundByTick = tick => {
    for (let i = model.rounds.length - 1; i >= 0; i--) {
      if (tick >= model.rounds[i].startTick) return model.rounds[i];
    }
    return model.rounds[0];
  };

  for (const tick of ticks) {
    const round = roundByTick(tick);
    if (!round) continue;
    const rows = model.rowsByTick.get(tick);
    if (!rows || !rows.size) continue;
    const phase = tick >= round.endTick ? 'over' : tick >= round.freezeEndTick ? 'live' : 'freezetime';
    const localRow = rows.get(pov.steamid);
    const localAlive = !!(localRow && localRow.alive && localRow.health > 0);
    let shownId = pov.steamid;
    let watching = false;
    if (!localAlive && args.spectate === 'teammate' && localRow) {
      const mate = [...rows.values()]
        .filter(r => r.team === localRow.team && r.alive && r.health > 0)
        .sort((a, b) => String(a.steamid).localeCompare(String(b.steamid)))[0];
      if (mate) {
        shownId = mate.steamid;
        watching = true;
      }
    }
    const payload = buildPayload({
      model,
      pov,
      povArg: args.pov,
      round,
      tick,
      rows,
      phase,
      shownId,
      watching,
      baseTimestamp: args.baseTimestamp,
      tickrate: args.tickrate,
      roundWinsEnabled: args.roundWins,
      warnings,
      isGameover: false
    });
    if (!payload) continue;
    payloads.push(payload);
    summary.counts.payloads += 1;
    summary.counts.phases[phase] = (summary.counts.phases[phase] || 0) + 1;
    if (watching) summary.counts.spectatingPayloads += 1;
    if (!localAlive) summary.counts.localDeadPayloads += 1;
    const bombState = payload.round?.bomb || 'none';
    summary.counts.bombStates[bombState] = (summary.counts.bombStates[bombState] || 0) + 1;
    for (const section of Object.keys(payload)) {
      summary.counts.topLevelSections[section] = (summary.counts.topLevelSections[section] || 0) + 1;
    }
    for (const w of Object.values(payload.player?.weapons || {})) {
      if (w.name) summary.weaponNames[w.name] = (summary.weaponNames[w.name] || 0) + 1;
    }
    const rc = (summary.roundCounts[round.num] ||= { phases: {}, payloads: 0, spectating: 0 });
    rc.payloads += 1;
    rc.phases[phase] = (rc.phases[phase] || 0) + 1;
    if (watching) rc.spectating += 1;
  }

  if (args.gameover && model.rounds.length) {
    const last = model.rounds[model.rounds.length - 1];
    const rows = model.rowsByTick.get(last.endTick) || new Map();
    const localRow = rows.get(pov.steamid);
    let shownId = pov.steamid;
    let watching = false;
    if (!(localRow && localRow.alive && localRow.health > 0) && args.spectate === 'teammate' && localRow) {
      const mate = [...rows.values()]
        .filter(r => r.team === localRow.team && r.alive && r.health > 0)
        .sort((a, b) => String(a.steamid).localeCompare(String(b.steamid)))[0];
      if (mate) {
        shownId = mate.steamid;
        watching = true;
      }
    }
    const payload = buildPayload({
      model,
      pov,
      povArg: args.pov,
      round: last,
      tick: last.endTick,
      rows,
      phase: 'over',
      shownId,
      watching,
      baseTimestamp: args.baseTimestamp,
      tickrate: args.tickrate,
      roundWinsEnabled: args.roundWins,
      warnings,
      isGameover: true
    });
    if (payload) {
      payloads.push(payload);
      summary.counts.payloads += 1;
      summary.counts.phases.gameover = (summary.counts.phases.gameover || 0) + 1;
      for (const section of Object.keys(payload)) {
        summary.counts.topLevelSections[section] = (summary.counts.topLevelSections[section] || 0) + 1;
      }
    }
  }

  summary.rounds = model.rounds.map(r => {
    const prog = model.progression.get(r.num);
    return {
      round: r.num,
      halfStart: prog.halfStart,
      overtime: prog.overtime,
      winner: r.winner,
      reason: r.reason,
      planted: prog.planted,
      defused: prog.defused,
      exploded: prog.exploded,
      startTick: r.startTick,
      freezeEndTick: r.freezeEndTick,
      endTick: r.endTick,
      startMoney: startMoneyForRound(r.num),
      payloadsByPhase: summary.roundCounts[r.num]?.phases || {},
      spectatingPayloads: summary.roundCounts[r.num]?.spectating || 0
    };
  });
  summary.coverage = {
    topLevelSections: Object.keys(summary.counts.topLevelSections).sort(),
    playerFields: ['steamid', 'name', 'observer_slot', 'team', 'activity', 'match_stats', 'state', 'weapons'],
    stateFields: ['health', 'armor', 'helmet', 'defusekit', 'flashed', 'smoked', 'burning', 'money', 'round_kills', 'round_killhs', 'round_totaldmg', 'equip_value'],
    mapFields: ['mode', 'name', 'phase', 'round', 'team_ct', 'team_t', 'num_matches_to_win_series', ...(args.roundWins ? ['round_wins'] : [])],
    excludes: ['allplayers', 'bomb (root)', 'phase_countdowns', 'position/forward', 'allgrenades', 'auth', 'tournamentdraft'],
    notes: [
      'Live-player single-POV cfg only: enemy state is never injected.',
      'When local dies and --spectate teammate, the player block is an alive teammate with spectarget (matching real GSI player switch).',
      'map.round_wins is included by default because Gegenschlag default live cfg requests map_round_wins; old recorded GGSC fixtures lacked it.',
      'Payloads are full snapshots per sampled tick, not sparse deltas; previously/added delta blocks are not synthesized.',
      'player.activity is always playing; menu/scoreboard activity is not simulated.'
    ]
  };
  summary.warnings = [...new Set(warnings)].slice(0, 200);

  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  const outStream = fs.createWriteStream(args.out);
  for (const payload of payloads) outStream.write(JSON.stringify(payload) + '\n');
  outStream.end();
  if (args.summary) {
    fs.mkdirSync(path.dirname(path.resolve(args.summary)), { recursive: true });
    fs.writeFileSync(args.summary, JSON.stringify(summary, null, 2) + '\n');
  }
  console.log(
    JSON.stringify(
      {
        demo: model.demoName,
        map: model.mapName,
        pov: summary.pov,
        payloads: summary.counts.payloads,
        phases: summary.counts.phases,
        spectatingPayloads: summary.counts.spectatingPayloads,
        localDeadPayloads: summary.counts.localDeadPayloads,
        out: args.out,
        summary: args.summary || null
      },
      null,
      2
    )
  );
}

main();
