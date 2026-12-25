#!/usr/bin/env node
// Extract per-round, per-team/player ground truth from local CS2 demos for
// OFFLINE evaluation only (never live input). Outputs one JSON per demo plus
// index.json under a gitignored eval directory (contains real player IDs/names).

import fs from 'node:fs';
import path from 'node:path';
import {
  loadDemoParser,
  loadDemoModel,
  resolveDemolabDir,
  startMoneyForRound,
  roundDamageFor
} from '../demo-gsi/demo_lib.mjs';

const TEAMKILL_PENALTY = -300;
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
  smokegrenade: 300, decoy: 300,
  planted_c4: 0, world: 0, '': 0
};

function killAwardFor(weapon, isTeamkill) {
  if (isTeamkill) return TEAMKILL_PENALTY;
  const key = String(weapon || '').toLowerCase().replace(/^weapon_/, '').replace(/[- ]/g, '_');
  return Object.prototype.hasOwnProperty.call(KILL_AWARDS, key) ? KILL_AWARDS[key] : 0;
}

const RIFLE_RE = /^(AK-47|M4A1-S|M4A4|Galil AR|FAMAS|SSG 08|SG 553|AUG|G3SG1|SCAR-20)$/;
const AWP_RE = /^AWP$/;
const PRIMARY_RE = /^(AK-47|M4A1-S|M4A4|Galil AR|FAMAS|SSG 08|SG 553|AUG|G3SG1|SCAR-20|AWP|MP9|MAC-10|MP7|MP5-SD|UMP-45|P90|PP-Bizon|Nova|XM1014|MAG-7|Sawed-Off|Negev|M249)$/;
const SMG_RE = /^(MP9|MAC-10|MP7|MP5-SD|UMP-45|P90|PP-Bizon)$/;
const PISTOL_RE = /^(Glock-18|USP-S|Dual Berettas|P250|Tec-9|Five-SeveN|CZ75-Auto|Desert Eagle|R8 Revolver)$/;
const NADE_RE = /Grenade|Flashbang|Molotov/i;
const KNIFE_RE = /knife|bayonet|karambit|daggers|talon|m9|skeleton|stiletto|ursus|nomad|paracord|survival|huntsman|falchion|bowie|butterfly|shadow/i;

function playerObservedTag(row) {
  const items = row.inventory || [];
  const primary = items.some(i => PRIMARY_RE.test(i));
  const armor = row.armorValue > 0 || row.hasHelmet;
  const equip = row.equipValue;
  if (equip >= 4000 || (primary && armor && equip >= 3500)) return 'full';
  if (equip >= 2000 || (primary && armor)) return 'half';
  if (equip >= 1000 || primary) return 'force';
  return 'eco';
}

function teamStructureTag(players) {
  const n = players.length || 1;
  const prim = players.filter(p => p.inventory.some(i => PRIMARY_RE.test(i)));
  const rifles = players.filter(p => p.inventory.some(i => RIFLE_RE.test(i) || AWP_RE.test(i)));
  const armored = players.filter(p => p.equipValue > 0 && (p.hasHelmet || p.armorValue > 0));
  const totalEquip = players.reduce((s, p) => s + p.equipValue, 0);
  const avgEquip = totalEquip / n;
  const maxEquip = Math.max(0, ...players.map(p => p.equipValue));
  if (rifles.length >= 4 && armored.length >= 4) return 'full';
  if (rifles.length >= 2 || prim.length >= 3) return 'half';
  if (prim.length >= 2) return 'force';
  if (prim.length === 1 || maxEquip >= 2000 || avgEquip >= 1500) return 'force';
  return 'eco';
}

function demoLabAvgEquipTag(players, avgMoney, firstOfHalf) {
  const avgEquip = players.reduce((s, p) => s + p.equipValue, 0) / (players.length || 1);
  if (firstOfHalf && avgMoney <= 1000) return 'pistol';
  if (avgEquip < 2000) return 'eco';
  if (avgEquip < 3500) return 'force';
  return 'full';
}

function isHalfStart(round) {
  return round === 1 || round === 13 || (round >= 25 && (round - 25) % 3 === 0);
}

function statsBefore(model, playerId, tick) {
  let kills = 0, assists = 0, deaths = 0, headshots = 0, damage = 0;
  for (const k of model.kills) {
    if (k.tick >= tick) continue;
    if (k.attacker === playerId && !k.teamkill && !k.suicide) {
      kills += 1;
      if (k.headshot) headshots += 1;
    }
    if (k.assister === playerId) assists += 1;
    if (k.victim === playerId) deaths += 1;
  }
  for (const h of model.hurt) {
    if (h.tick >= tick) continue;
    if (h.attacker === playerId && h.attackerTeam !== h.victimTeam) damage += h.dmgHealth || 0;
  }
  return { kills, assists, deaths, headshots, damage };
}

export function extractDemoGroundTruth(demoPath, parser, options = {}) {
  const model = loadDemoModel(demoPath, parser, { tickrate: options.tickrate || 64, sampleIntervalTicks: 0 });
  const roundsOut = [];
  const roundIndexByNum = new Map(model.rounds.map((r, i) => [r.num, i]));

  for (let i = 0; i < model.rounds.length; i++) {
    const r = model.rounds[i];
    const nextRound = model.rounds[i + 1] || null;
    const prog = model.progression.get(r.num);
    const rowsFreeze = model.rowsByTick.get(r.freezeEndTick) || new Map();
    const rowsPreEnd = model.rowsByTick.get(Math.max(1, r.endTick - 1)) || new Map();
    const rowsEnd = model.rowsByTick.get(r.endTick) || new Map();
    const rowsNextFreeze = nextRound ? model.rowsByTick.get(nextRound.freezeEndTick) || new Map() : new Map();
    const roster = model.roundRosters[r.num] || {};
    const kills = model.kills.filter(k => k.round === r.num).map(k => {
      const sameTeam = k.attacker && k.victim && k.attackerTeam && k.victimTeam && k.attackerTeam === k.victimTeam;
      const isTeamkill = !!(k.attacker && k.victim && k.attacker !== k.victim && sameTeam);
      const award = k.attacker ? killAwardFor(k.weapon, isTeamkill) : 0;
      return { ...k, teamkill: isTeamkill, award };
    });
    const bombEvents = model.bombEvents.filter(b => b.round === r.num);
    const plantedEv = bombEvents.find(b => b.type === 'planted');
    const defusedEv = bombEvents.find(b => b.type === 'defused');
    const explodedEv = bombEvents.find(b => b.type === 'exploded');
    const tDeaths = new Set();
    for (const k of kills) if (k.victimTeam === 'T') tDeaths.add(k.victim);
    const tDeathsCount = tDeaths.size;
    const teams = {};

    for (const side of ['CT', 'T']) {
      const sidePlayers = Object.values(roster).filter(p => p.team === side).sort((a, b) => a.steamid.localeCompare(b.steamid));
      const players = {};
      for (const p of sidePlayers) {
        const row = rowsFreeze.get(p.steamid);
        if (!row) continue;
        const preEndRow = rowsPreEnd.get(p.steamid) || rowsEnd.get(p.steamid) || row;
        const endRow = rowsEnd.get(p.steamid) || preEndRow;
        const won = side === r.winner;
        const isPlanter = !!(plantedEv && plantedEv.player === p.steamid);
        const isDefuser = !!(defusedEv && defusedEv.player === p.steamid);
        const death = kills.find(k => k.victim === p.steamid && k.tick <= r.endTick);
        const deathAfterEnd = kills.find(k => k.victim === p.steamid && k.tick > r.endTick);
        const aliveAtEnd = !death;
        const killEventsForPlayer = kills.filter(k => k.attacker === p.steamid && !k.suicide);
        const killAwards = killEventsForPlayer.reduce((s, k) => s + k.award, 0);
        const roundKills = kills.filter(k => k.attacker === p.steamid && !k.teamkill && !k.suicide);
        const roundHeadshots = roundKills.filter(k => k.headshot).length;
        const lines = [];
        if (won) {
          const winAmount = r.reason === 'bomb_exploded' || r.reason === 'bomb_defused' ? 3500 : 3250;
          lines.push({ code: 'win.round', amount: winAmount });
          if (side === 'CT' && isDefuser) lines.push({ code: 'win.defuser', amount: 300 });
        } else {
          const timeoutZero = side === 'T' && r.reason === 'time_ran_out' && !plantedEv && aliveAtEnd;
          if (timeoutZero) {
            lines.push({ code: 'loss.timeout_zero', amount: 0 });
          } else {
            const lb = side === 'CT' ? prog.lossBonus.ctLossPaid : prog.lossBonus.tLossPaid;
            lines.push({ code: 'loss.bonus', amount: lb ?? 0 });
            if (side === 'T' && plantedEv && defusedEv) lines.push({ code: 'loss.t_defused', amount: 600 });
          }
        }
        if (isPlanter) lines.push({ code: 'plant.bonus', amount: 300 });
        if (side === 'CT' && tDeathsCount > 0) lines.push({ code: 'ct.team_kill_bonus', amount: 50 * tDeathsCount });
        if (killAwards !== 0) lines.push({ code: 'kill.awards', amount: killAwards });
        const totalRoundIncome = lines.reduce((s, l) => s + l.amount, 0);
        const roundEndLines = lines.filter(l => l.code !== 'kill.awards' && l.code !== 'plant.bonus');
        const roundEndIncome = roundEndLines.reduce((s, l) => s + l.amount, 0);
        const lateKillAwards = kills
          .filter(k => k.attacker === p.steamid && k.tick >= r.endTick && !k.suicide)
          .reduce((s, k) => s + k.award, 0);
        const latePlantBonus = plantedEv && plantedEv.tick >= r.endTick && plantedEv.player === p.steamid ? 300 : 0;
        const preEndMoney = preEndRow.balance;
        const predictedNextMoney = Math.min(16000, preEndMoney + lateKillAwards + latePlantBonus + roundEndIncome);
        const nextRow = nextRound ? rowsNextFreeze.get(p.steamid) : null;
        const nextPreBuyMoney = nextRow ? nextRow.balance + nextRow.cashSpent : null;
        const nextIsHalfStart = nextRound ? isHalfStart(nextRound.num) : false;
        const incomeResidual = nextPreBuyMoney != null && !nextIsHalfStart ? nextPreBuyMoney - predictedNextMoney : null;
        players[p.steamid] = {
          steamid: p.steamid,
          name: p.name,
          side,
          preBuyMoney: row.balance + row.cashSpent,
          postBuyMoney: row.balance,
          spent: row.cashSpent,
          spentAtEnd: preEndRow.cashSpent,
          lateSpend: Math.max(0, preEndRow.cashSpent - row.cashSpent),
          preEndMoney,
          endTickMoney: endRow.balance,
          equipValue: row.equipValue,
          inventory: row.inventory,
          armorValue: row.armorValue,
          hasHelmet: row.hasHelmet,
          hasDefuser: row.hasDefuser,
          nadeCount: row.inventory.filter(i => NADE_RE.test(i)).length,
          primary: row.inventory.some(i => PRIMARY_RE.test(i)),
          rifles: row.inventory.filter(i => RIFLE_RE.test(i) || AWP_RE.test(i)),
          actualTag: playerObservedTag(row),
          aliveAtEnd,
          diedAtTick: death ? death.tick : null,
          diedAfterEndTick: deathAfterEnd ? deathAfterEnd.tick : null,
          roundKills: roundKills.length,
          roundHeadshots,
          killAwards,
          plantBonus: isPlanter ? 300 : 0,
          defuseBonus: side === 'CT' && isDefuser ? 300 : 0,
          winReward: won ? (r.reason === 'bomb_exploded' || r.reason === 'bomb_defused' ? 3500 : 3250) : 0,
          lossBonus: !won ? (side === 'CT' ? prog.lossBonus.ctLossPaid : prog.lossBonus.tLossPaid) : null,
          tDefusedBonus: !won && side === 'T' && plantedEv && defusedEv ? 600 : 0,
          ctTeamBonus: side === 'CT' ? 50 * tDeathsCount : 0,
          timeoutZero: !won && side === 'T' && r.reason === 'time_ran_out' && !plantedEv && aliveAtEnd,
          incomeLines: lines,
          roundEndIncomeLines: roundEndLines,
          roundEndIncome,
          totalRoundIncome,
          lateKillAwards,
          latePlantBonus,
          predictedNextMoney,
          nextPreBuyMoney,
          incomeResidual,
          matchStatsBefore: statsBefore(model, p.steamid, r.startTick),
          matchStatsAfter: statsBefore(model, p.steamid, r.endTick)
        };
      }
      const plist = Object.values(players);
      const totals = {
        preBuyMoney: plist.reduce((s, p) => s + p.preBuyMoney, 0),
        postBuyMoney: plist.reduce((s, p) => s + p.postBuyMoney, 0),
        spent: plist.reduce((s, p) => s + p.spent, 0),
        equipValue: plist.reduce((s, p) => s + p.equipValue, 0),
        avgPreBuyMoney: plist.length ? Math.round(plist.reduce((s, p) => s + p.preBuyMoney, 0) / plist.length) : null,
        avgPostBuyMoney: plist.length ? Math.round(plist.reduce((s, p) => s + p.postBuyMoney, 0) / plist.length) : null,
        avgEquipValue: plist.length ? Math.round(plist.reduce((s, p) => s + p.equipValue, 0) / plist.length) : null,
        playersKnown: plist.length
      };
      teams[side] = {
        side,
        players,
        totals,
        structureTag: teamStructureTag(plist.map(p => ({ inventory: p.inventory, equipValue: p.equipValue, armorValue: p.armorValue, hasHelmet: p.hasHelmet }))),
        demoLabAvgEquipTag: demoLabAvgEquipTag(plist.map(p => ({ equipValue: p.equipValue })), totals.avgPreBuyMoney, prog.halfStart),
        playerTagVotes: plist.reduce((acc, p) => { acc[p.actualTag] = (acc[p.actualTag] || 0) + 1; return acc; }, {})
      };
    }

    roundsOut.push({
      round: r.num,
      halfStart: prog.halfStart,
      overtime: prog.overtime,
      startTick: r.startTick,
      freezeEndTick: r.freezeEndTick,
      endTick: r.endTick,
      nextStartTick: r.nextStartTick,
      winner: r.winner,
      reason: r.reason,
      planted: !!plantedEv,
      plantedTick: plantedEv ? plantedEv.tick : null,
      planter: plantedEv ? plantedEv.player : null,
      bombSite: plantedEv ? plantedEv.site : null,
      defused: !!defusedEv,
      defusedTick: defusedEv ? defusedEv.tick : null,
      defuser: defusedEv ? defusedEv.player : null,
      exploded: !!explodedEv,
      explodedTick: explodedEv ? explodedEv.tick : null,
      tDeaths: [...tDeaths],
      tDeathsCount,
      ctTeamKillBonusPerPlayer: 50 * tDeathsCount,
      lossBonusPaid: { CT: prog.lossBonus.ctLossPaid, T: prog.lossBonus.tLossPaid },
      scoreBefore: prog.before.score,
      scoreAfter: prog.after.score,
      lossStreakBefore: prog.before.streak,
      lossStreakAfter: prog.after.streak,
      expectedStartMoney: startMoneyForRound(r.num),
      bombEvents,
      kills,
      teams
    });
  }

  return {
    format: 0,
    generatedBy: 'scripts/enemy-economy/extract_ground_truth.mjs',
    demo: {
      file: path.basename(demoPath),
      map: model.mapName,
      tickrate: model.tickrate,
      patchVersion: model.patchVersion,
      rounds: model.rounds.length,
      players: model.players.map(p => ({ steamid: p.steamid, name: p.name }))
    },
    rounds: roundsOut
  };
}

function parseArgs(argv) {
  const args = { demosDir: null, demolab: null, outDir: null, demos: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--demos-dir') args.demosDir = next();
    else if (a === '--demolab') args.demolab = next();
    else if (a === '--out-dir') args.outDir = next();
    else if (a === '--demo') args.demos.push(next());
    else if (a === '--help' || a === '-h') args.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return args;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/enemy-economy/extract_ground_truth.mjs [--demos-dir <dir>] [--demo <file.dem> ...] [--out-dir eval/enemy-economy/ground-truth] [--demolab <dir>]');
    process.exit(0);
  }
  const { parser, demolabDir } = loadDemoParser(args.demolab);
  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', '..');
  const demosDir = args.demosDir || process.env.DEMOS_DIR || path.resolve(resolveDemolabDir(args.demolab), 'demos');
  const outDir = args.outDir || path.join(repoRoot, 'eval', 'enemy-economy', 'ground-truth');
  fs.mkdirSync(outDir, { recursive: true });
  const demoFiles = args.demos.length
    ? args.demos.map(f => path.resolve(f))
    : fs.readdirSync(demosDir).filter(f => f.endsWith('.dem')).sort().map(f => path.join(demosDir, f));
  const index = {
    format: 0,
    generatedBy: 'scripts/enemy-economy/extract_ground_truth.mjs',
    demolabDir,
    demosDir,
    demos: []
  };
  for (const file of demoFiles) {
    const t0 = Date.now();
    const gt = extractDemoGroundTruth(file, parser);
    const slug = path.basename(file).replace(/\.dem$/i, '');
    const outPath = path.join(outDir, `${slug}.json`);
    fs.writeFileSync(outPath, JSON.stringify(gt));
    const residualCount = gt.rounds.reduce((acc, r) => {
      for (const t of Object.values(r.teams)) {
        for (const p of Object.values(t.players)) {
          if (p.incomeResidual != null) {
            acc.total += 1;
            if (p.incomeResidual === 0) acc.exact += 1;
          }
        }
      }
      return acc;
    }, { total: 0, exact: 0 });
    // Player-round observedIncome vs predictedIncome excludes half reset/reset purchases? See README.
    const summary = {
      slug,
      file: path.basename(file),
      map: gt.demo.map,
      rounds: gt.rounds.length,
      players: gt.demo.players.length,
      outPath,
      incomeChecks: residualCount.total,
      incomeExact: residualCount.exact,
      incomeExactPct: residualCount.total ? Number(((100 * residualCount.exact) / residualCount.total).toFixed(2)) : null,
      elapsedMs: Date.now() - t0
    };
    index.demos.push(summary);
    console.error(`ground-truth ${slug}: ${summary.rounds} rounds, income exact ${summary.incomeExact}/${summary.incomeChecks} (${summary.incomeExactPct}%), ${summary.elapsedMs}ms`);
  }
  index.corpus = {
    demos: index.demos.length,
    rounds: index.demos.reduce((s, d) => s + d.rounds, 0),
    incomeChecks: index.demos.reduce((s, d) => s + d.incomeChecks, 0),
    incomeExact: index.demos.reduce((s, d) => s + d.incomeExact, 0)
  };
  index.corpus.incomeExactPct = index.corpus.incomeChecks
    ? Number(((100 * index.corpus.incomeExact) / index.corpus.incomeChecks).toFixed(2))
    : null;
  fs.writeFileSync(path.join(outDir, 'index.json'), JSON.stringify(index, null, 2) + '\n');
  console.log(JSON.stringify(index.corpus, null, 2));
}
