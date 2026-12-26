#!/usr/bin/env node
// Evaluate post-match smoothing prediction JSONL (team and/or player targets)
// against demo ground truth. Reports team MAE/bias/RMSE/coverage/width, pooled
// per-player metrics, cap violations and per-demo spread. Real demo-derived
// outputs stay under gitignored eval/.
//
// Usage:
//   node scripts/economy-foundation/evaluate_smoothing.mjs \
//     --ground-truth-dir eval/enemy-economy/ground-truth \
//     --predictions-dir eval/economy-foundation/smoothing_iter4_final \
//     --out eval/economy-foundation/smoothing_iter4_report.json

import fs from 'node:fs';
import path from 'node:path';

function parseArgs(argv) {
  const args = {
    gtDir: 'eval/enemy-economy/ground-truth',
    predDir: 'eval/economy-foundation/smoothing_iter4_final',
    out: 'eval/economy-foundation/smoothing_iter4_report.json'
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${a}`);
      return argv[++i];
    };
    if (a === '--ground-truth-dir') args.gtDir = next();
    else if (a === '--predictions-dir') args.predDir = next();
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
        const players = {};
        let endSum = 0;
        let known = 0;
        for (const [id, p] of Object.entries(team.players || {})) {
          const end = Number(p.predictedNextMoney);
          if (Number.isFinite(end)) {
            endSum += end;
            known += 1;
          }
          players[id] = {
            id,
            name: p.name,
            pre: p.preBuyMoney,
            post: p.postBuyMoney,
            spent: p.spent,
            end: Number.isFinite(end) ? end : null,
            preBuyMoney: p.preBuyMoney,
            postBuyMoney: p.postBuyMoney,
            spentValue: p.spent,
            prevEnd: p.preBuyMoney,
            income: p.totalRoundIncome,
            inventory: p.inventory || []
          };
        }
        truth.set(`${demo.slug}|${r.round}|${side}`, {
          demo: demo.slug,
          round: r.round,
          side,
          team: {
            pre: team.totals.preBuyMoney,
            post: team.totals.postBuyMoney,
            spent: team.totals.spent,
            end: known ? endSum : null
          },
          players
        });
      }
    }
  }
  return truth;
}

function newAcc() {
  return { n: 0, maeSum: 0, biasSum: 0, sqSum: 0, covered: 0, intervals: 0, widthSum: 0, highCap: 0, pointCap: 0 };
}
function addPred(acc, truth, pred, capCheck = false) {
  if (truth == null || !Number.isFinite(truth) || !pred || !Number.isFinite(pred.point)) return;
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
  if (capCheck) {
    if (pred.point > 16000 + 1e-6) acc.pointCap += 1;
    if (Number.isFinite(pred.high) && pred.high > 16000 + 1e-6) acc.highCap += 1;
  }
}
function summarize(acc) {
  if (!acc.n) return null;
  return {
    n: acc.n,
    mae: r2(acc.maeSum / acc.n),
    bias: r2(acc.biasSum / acc.n),
    rmse: r2(Math.sqrt(acc.sqSum / acc.n)),
    intervalCoverage: acc.intervals ? r4(acc.covered / acc.intervals) : null,
    meanIntervalWidth: acc.intervals ? r2(acc.widthSum / acc.intervals) : null,
    capPointViolations: acc.pointCap,
    capHighViolations: acc.highCap
  };
}

function lookupPlayer(truthPlayers, key) {
  if (truthPlayers[key]) return truthPlayers[key];
  return Object.values(truthPlayers).find(p => p.name === key || p.id === key) || null;
}

function evaluateScenario(file, truth) {
  const scenario = file.replace(/\.jsonl$/, '');
  const acc = {
    team: { pre: newAcc(), post: newAcc(), spent: newAcc(), end: newAcc() },
    player: { pre: newAcc(), post: newAcc(), spent: newAcc(), end: newAcc() }
  };
  const meta = {};
  const byDemo = {};
  let records = 0;
  for (const line of fs.readFileSync(file, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    const row = JSON.parse(line);
    const t = truth.get(`${row.demo}|${row.round}|${row.side}`);
    if (!t) continue;
    records += 1;
    for (const k of ['method', 'version', 'playerMode', 'playerAttribution', 'observationMode', 'priorSource', 'priorVariant']) {
      if (meta[k] == null && row[k] != null) meta[k] = row[k];
    }
    byDemo[row.demo] ||= { n: 0, teamPreMaeSum: 0, teamPostMaeSum: 0, teamSpentMaeSum: 0, playerPreMaeSum: 0, playerPostMaeSum: 0, playerPreN: 0 };
    const demoAcc = byDemo[row.demo];
    demoAcc.n += 1;
    const teamTargets = row.targets || {};
    const teamPreds = {
      pre: teamTargets.team_pre_buy_money,
      post: teamTargets.team_post_buy_money,
      spent: teamTargets.team_spent,
      end: teamTargets.team_end_cash
    };
    // end cash only present in player-mode team output? not serialized currently for team; skip if absent
    for (const [key, pred] of Object.entries(teamPreds)) {
      const truthVal = t.team[key];
      addPred(acc.team[key], truthVal, pred);
      if (pred && Number.isFinite(pred.point) && truthVal != null) {
        const err = Math.abs(pred.point - truthVal);
        if (key === 'pre') demoAcc.teamPreMaeSum += err;
        if (key === 'post') demoAcc.teamPostMaeSum += err;
        if (key === 'spent') demoAcc.teamSpentMaeSum += err;
      }
    }
    // Player predictions (when present)
    if (teamTargets.players && typeof teamTargets.players === 'object') {
      for (const [key, playerPred] of Object.entries(teamTargets.players)) {
        const tp = lookupPlayer(t.players, key);
        if (!tp) continue;
        addPred(acc.player.pre, tp.pre, playerPred.pre_buy_money, true);
        addPred(acc.player.post, tp.post, playerPred.post_buy_money, true);
        addPred(acc.player.spent, tp.spent, playerPred.spent, true);
        addPred(acc.player.end, tp.end, playerPred.end_cash, true);
        if (Number.isFinite(playerPred?.pre_buy_money?.point)) {
          demoAcc.playerPreMaeSum += Math.abs(playerPred.pre_buy_money.point - tp.pre);
          demoAcc.playerPreN += 1;
        }
        if (Number.isFinite(playerPred?.post_buy_money?.point)) {
          demoAcc.playerPostMaeSum += Math.abs(playerPred.post_buy_money.point - tp.post);
        }
      }
    }
  }
  const demoSummary = {};
  for (const [demo, d] of Object.entries(byDemo).sort()) {
    demoSummary[demo] = {
      n: d.n,
      teamPreMae: r2(d.teamPreMaeSum / d.n),
      teamPostMae: r2(d.teamPostMaeSum / d.n),
      teamSpentMae: r2(d.teamSpentMaeSum / d.n),
      playerPreMae: d.playerPreN ? r2(d.playerPreMaeSum / d.playerPreN) : null,
      playerPostMae: d.playerPreN ? r2(d.playerPostMaeSum / d.playerPreN) : null
    };
  }
  return {
    scenario,
    records,
    meta,
    team: Object.fromEntries(Object.entries(acc.team).map(([k, v]) => [k, summarize(v)])),
    player: Object.fromEntries(Object.entries(acc.player).map(([k, v]) => [k, summarize(v)])),
    perDemo: demoSummary
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.help) {
    console.log('Usage: node scripts/economy-foundation/evaluate_smoothing.mjs [--ground-truth-dir dir] [--predictions-dir dir] [--out report.json]');
    process.exit(0);
  }
  const truth = loadTruth(args.gtDir);
  const files = fs.existsSync(args.predDir)
    ? fs.readdirSync(args.predDir).filter(f => f.endsWith('.jsonl')).sort()
    : [];
  const scenarios = files.map(f => evaluateScenario(path.join(args.predDir, f), truth));
  const report = {
    generatedBy: 'scripts/economy-foundation/evaluate_smoothing.mjs',
    predictionDir: args.predDir,
    scenarioCount: scenarios.length,
    scenarios
  };
  fs.mkdirSync(path.dirname(path.resolve(args.out)), { recursive: true });
  fs.writeFileSync(args.out, JSON.stringify(report, null, 2) + '\n');
  console.table(
    scenarios.map(s => ({
      scenario: s.scenario,
      teamPre: s.team.pre?.mae,
      teamPost: s.team.post?.mae,
      teamSpent: s.team.spent?.mae,
      teamCov: s.team.pre?.intervalCoverage,
      playerPre: s.player.pre?.mae ?? null,
      playerPost: s.player.post?.mae ?? null,
      playerSpent: s.player.spent?.mae ?? null,
      playerEnd: s.player.end?.mae ?? null,
      playerCov: s.player.pre?.intervalCoverage ?? null,
      capViol: s.player.end?.capHighViolations ?? null
    }))
  );
  console.log(JSON.stringify({ out: args.out, scenarios: scenarios.length }, null, 2));
}

main();
