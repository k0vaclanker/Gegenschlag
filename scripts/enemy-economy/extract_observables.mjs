#!/usr/bin/env node
// Build per-round offline observation records (what live GSI + perfect OCR
// killfeed + optional scoreboard capture could see) from ground-truth demo
// files. Ground-truth enemy truth is intentionally absent from these records;
// use the evaluation harness separately to compare predictions.
//
// Output JSONL under gitignored eval/ has one record per demo/POV/round.

import fs from 'node:fs';
import path from 'node:path';

function parseArgs(argv) {
  const args = { gtDir: null, out: null, povs: 'both', demos: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--out') args.out = next();
    else if (a === '--povs') args.povs = next();
    else if (a === '--demo') args.demos.push(next());
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

function initialPovs(gt, mode) {
  const r1 = gt.rounds[0];
  const players = Object.values(r1.teams.CT.players).concat(Object.values(r1.teams.T.players));
  const ct = Object.values(r1.teams.CT.players).sort((a, b) => a.steamid.localeCompare(b.steamid))[0];
  const t = Object.values(r1.teams.T.players).sort((a, b) => a.steamid.localeCompare(b.steamid))[0];
  if (mode === 'all') return [ct, t, ...players.filter(p => p.steamid !== ct?.steamid && p.steamid !== t?.steamid)];
  if (mode === 'ct') return ct ? [ct] : [];
  if (mode === 't') return t ? [t] : [];
  return [ct, t].filter(Boolean);
}

function publicBeforeRecord(gt, round, povId) {
  let localSide = null;
  let localPlayer = null;
  for (const side of ['CT', 'T']) {
    if (round.teams[side].players[povId]) {
      localSide = side;
      localPlayer = round.teams[side].players[povId];
    }
  }
  const enemySide = localSide === 'CT' ? 'T' : 'CT';
  return {
    localSide,
    enemySide,
    publicBefore: {
      map: gt.demo.map,
      round: round.round,
      halfStart: round.halfStart,
      overtime: round.overtime,
      expectedStartMoney: round.expectedStartMoney,
      scoreBefore: round.scoreBefore,
      lossStreakBefore: round.lossStreakBefore,
      localPlayer: localPlayer
        ? {
            steamid: localPlayer.steamid,
            name: localPlayer.name,
            side: localSide,
            postBuyMoney: localPlayer.postBuyMoney,
            equipValue: localPlayer.equipValue,
            armorValue: localPlayer.armorValue,
            hasHelmet: localPlayer.hasHelmet,
            hasDefuser: localPlayer.hasDefuser,
            inventory: localPlayer.inventory,
            actualTag: localPlayer.actualTag,
            // Live GSI exposes local `player.match_stats` before each round;
            // deltas between rounds reveal the local player's own kills/deaths.
            matchStatsBefore: localPlayer.matchStatsBefore ?? null
          }
        : null
    },
    scoreboardKdaFreeze: ['CT', 'T'].flatMap(side =>
      Object.values(round.teams[side].players).map(p => ({
        steamid: p.steamid,
        name: p.name,
        side,
        kills: p.matchStatsBefore.kills,
        deaths: p.matchStatsBefore.deaths,
        assists: p.matchStatsBefore.assists,
        headshots: p.matchStatsBefore.headshots,
        damage: p.matchStatsBefore.damage
      }))
    ),
    scoreboardMoneyFreeze: ['CT', 'T'].flatMap(side =>
      Object.values(round.teams[side].players).map(p => ({
        steamid: p.steamid,
        name: p.name,
        side,
        moneyPostBuy: p.postBuyMoney,
        equipmentValue: p.equipValue
      }))
    ),
    roundEvents: {
      kills: round.kills.map(k => ({
        tick: k.tick,
        round: k.round,
        attacker: k.attacker,
        attackerName: k.attackerName,
        attackerTeam: k.attackerTeam,
        victim: k.victim,
        victimName: k.victimName,
        victimTeam: k.victimTeam,
        assister: k.assister,
        assisterName: k.assisterName,
        assisterTeam: k.assisterTeam,
        weapon: k.weapon,
        headshot: k.headshot,
        teamkill: k.teamkill,
        suicide: k.suicide,
        award: k.award,
        relativeToEndTick: k.tick - round.endTick
      })),
      bombEvents: round.bombEvents.map(b => ({
        tick: b.tick,
        type: b.type,
        player: b.player,
        team: b.team,
        site: b.site,
        relativeToEndTick: b.tick - round.endTick
      })),
      outcome: {
        winner: round.winner,
        reason: round.reason,
        planted: round.planted,
        plantedTick: round.plantedTick,
        planter: round.planter,
        defuser: round.defuser,
        // Objective win state at round end: a bomb detonation/defuse after the
        // round actually ended (e.g. all CT killed before detonation) does not
        // turn an elimination win into the $3,500 objective reward.
        defused: round.defused && round.defusedTick != null && round.defusedTick <= round.endTick,
        defusedTick: round.defusedTick,
        exploded: round.exploded && round.explodedTick != null && round.explodedTick <= round.endTick,
        explodedTick: round.explodedTick,
        lateBombEventsAfterEnd: round.bombEvents.filter(b => b.tick > round.endTick),
        lossBonusPaid: round.lossBonusPaid,
        scoreAfter: round.scoreAfter,
        lossStreakAfter: round.lossStreakAfter
      }
    }
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/enemy-economy/extract_observables.mjs --ground-truth-dir <dir> --out <observables.jsonl> [--povs both|ct|t|all]');
    process.exit(0);
  }
  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', '..');
  const gtDir = args.gtDir || path.join(repoRoot, 'eval', 'enemy-economy', 'ground-truth');
  const out = args.out || path.join(repoRoot, 'eval', 'enemy-economy', 'observables.jsonl');
  const index = JSON.parse(fs.readFileSync(path.join(gtDir, 'index.json'), 'utf8'));
  const demos = args.demos.length ? args.demos : index.demos.map(d => d.slug);
  fs.mkdirSync(path.dirname(path.resolve(out)), { recursive: true });
  const stream = fs.createWriteStream(out);
  let count = 0;
  for (const slug of demos) {
    const gt = JSON.parse(fs.readFileSync(path.join(gtDir, `${slug}.json`), 'utf8'));
    for (const pov of initialPovs(gt, args.povs)) {
      for (const round of gt.rounds) {
        const rec = publicBeforeRecord(gt, round, pov.steamid);
        const line = {
          demo: slug,
          pov: { steamid: pov.steamid, name: pov.name },
          round: round.round,
          enemySide: rec.enemySide,
          ...rec
        };
        stream.write(JSON.stringify(line) + '\n');
        count += 1;
      }
    }
  }
  stream.end();
  console.log(JSON.stringify({ out, records: count, demos: demos.length }, null, 2));
}

main();
