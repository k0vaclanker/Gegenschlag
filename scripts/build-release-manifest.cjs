#!/usr/bin/env node
// Builds staged Gegenschlag release manifest.json (file size/SHA-256 list + contract pins) and,
// with `--pin`, a combined multi-platform release-pin candidate JSON for DemoLab pin bumps. Read-only
// outside the explicit output files; no network.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const ROOT = path.join(__dirname, '..');

function sha256Buffer(buffer) {
  return crypto.createHash('sha256').update(buffer).digest('hex');
}

function sha256File(file) {
  return sha256Buffer(fs.readFileSync(file));
}

function listFiles(dir, base = dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) listFiles(full, base, out);
    else if (entry.isFile()) out.push(path.relative(base, full).replace(/\\/g, '/'));
  }
  return out;
}

function parseCli(argv = process.argv.slice(2)) {
  const opts = { dir: null, commit: '', platform: '', tag: '', pin: false, pinOut: null, assets: [], contract: null, help: false };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const take = () => {
      const value = argv[++i];
      if (!value || value.startsWith('--')) throw new Error(`${arg} requires a value`);
      return value;
    };
    if (arg === '--dir') opts.dir = path.resolve(take());
    else if (arg === '--commit') opts.commit = take();
    else if (arg === '--platform') opts.platform = take();
    else if (arg === '--tag') opts.tag = take();
    else if (arg === '--pin') opts.pin = true;
    else if (arg === '--pin-out') opts.pinOut = path.resolve(take());
    else if (arg === '--asset') {
      const raw = take();
      const eq = raw.indexOf('=');
      if (eq <= 0) throw new Error('--asset must be <platform>=<file>');
      opts.assets.push({ platform: raw.slice(0, eq), file: path.resolve(raw.slice(eq + 1)) });
    } else if (arg === '--contract') opts.contract = path.resolve(take());
    else if (arg === '--help' || arg === '-h') opts.help = true;
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

const HELP = `Usage:
  node scripts/build-release-manifest.cjs --dir <stagedDir> --commit <sha> --platform <win32-x64|linux-x64> [--contract <file>]
  node scripts/build-release-manifest.cjs --pin --commit <sha> --tag <tag> --pin-out <file> --asset <platform>=<archive> [...] [--contract <file>]
Writes manifest.json in the staged directory (or a combined release-pin candidate JSON with --pin).`;

function loadContract(file) {
  const contractPath = file || path.join(ROOT, 'contracts', 'demolab-contract.json');
  const data = fs.readFileSync(contractPath);
  return { contractPath, data, json: JSON.parse(data.toString('utf8')) };
}

function buildManifest({ dir, commit, platform, contractFile }) {
  if (!dir || !fs.existsSync(dir)) throw new Error('--dir must point to an existing staged directory');
  if (!/^[0-9a-f]{40}$/.test(commit || '')) throw new Error('--commit must be a full 40-character commit SHA');
  const { data, json } = loadContract(contractFile);
  if (!platform) throw new Error('--platform is required');
  const releaseAsset = json.release?.assets?.[platform];
  if (!releaseAsset) throw new Error(`contract has no release asset entry for platform ${platform}`);
  const files = {};
  for (const rel of listFiles(dir)) {
    if (rel === 'manifest.json') continue;
    const full = path.join(dir, ...rel.split('/'));
    files[rel] = { size: fs.statSync(full).size, sha256: sha256File(full) };
  }
  const manifest = {
    schema: 1,
    id: 'gegenschlag-engine',
    repository: json.repository,
    commit,
    platform,
    version: json.version,
    engine: json.engine,
    protocol: json.protocol,
    rulesetVersion: json.rulesetVersion,
    features: json.features,
    contract: { file: 'contracts/demolab-contract.json', sha256: sha256Buffer(data) },
    files
  };
  fs.writeFileSync(path.join(dir, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);
  return { manifest, contractJson: json };
}

function buildReleasePin({ commit, tag, assets, contractFile }) {
  if (!/^[0-9a-f]{40}$/.test(commit || '')) throw new Error('--commit must be a full 40-character commit SHA');
  if (!Array.isArray(assets) || assets.length === 0) throw new Error('--pin requires at least one --asset <platform>=<file>');
  const { data, json } = loadContract(contractFile);
  const releaseAssets = {};
  for (const { platform, file } of assets) {
    const expected = json.release?.assets?.[platform];
    if (!expected) throw new Error(`contract has no release asset entry for platform ${platform}`);
    if (!fs.existsSync(file)) throw new Error(`asset archive missing: ${file}`);
    const actualName = path.basename(file);
    if (actualName !== expected.name) throw new Error(`asset ${file} must be named ${expected.name}`);
    releaseAssets[platform] = {
      name: expected.name,
      archiveRoot: expected.archiveRoot,
      binary: expected.binary,
      size: fs.statSync(file).size,
      sha256: sha256File(file)
    };
  }
  for (const platform of Object.keys(json.release?.assets || {})) {
    if (!releaseAssets[platform]) throw new Error(`missing release asset for platform ${platform}`);
  }
  return {
    schema: 1,
    id: 'gegenschlag-engine',
    repository: json.repository,
    tag: tag || null,
    commit,
    version: json.version,
    engine: json.engine,
    protocol: json.protocol,
    rulesetVersion: json.rulesetVersion,
    features: json.features,
    license: json.license,
    releaseAssets,
    contract: { file: 'contracts/demolab-contract.json', sha256: sha256Buffer(data) },
    obs: json.obs,
    ocr: {
      modelPinsFile: json.ocr.modelPinsFile,
      validatedAt: json.ocr.validatedAt,
      ocrRsCommit: json.ocr.ocrRsCommit,
      mnn: json.ocr.mnn
    }
  };
}

function main(argv = process.argv.slice(2)) {
  let opts;
  try {
    opts = parseCli(argv);
  } catch (error) {
    console.error(error.message);
    return 2;
  }
  if (opts.help) {
    console.log(HELP);
    return 0;
  }
  try {
    if (opts.pin) {
      if (!opts.pinOut) throw new Error('--pin requires --pin-out <file>');
      const pin = buildReleasePin({ commit: opts.commit, tag: opts.tag, assets: opts.assets, contractFile: opts.contract });
      fs.mkdirSync(path.dirname(opts.pinOut), { recursive: true });
      fs.writeFileSync(opts.pinOut, `${JSON.stringify(pin, null, 2)}\n`);
      console.log(`release pin: ${opts.pinOut}`);
      for (const [platform, asset] of Object.entries(pin.releaseAssets)) {
        console.log(`  ${platform}: ${asset.name} ${asset.size} bytes sha256 ${asset.sha256.slice(0, 12)}…`);
      }
      return 0;
    }
    if (!opts.dir) throw new Error('--dir is required');
    const { manifest } = buildManifest({ dir: opts.dir, commit: opts.commit, platform: opts.platform, contractFile: opts.contract });
    console.log(`wrote ${path.join(opts.dir, 'manifest.json')} (${manifest.platform}, ${Object.keys(manifest.files).length} files, commit ${opts.commit.slice(0, 8)})`);
    return 0;
  } catch (error) {
    console.error(`build-release-manifest: ${error.message}`);
    return 1;
  }
}

if (require.main === module) process.exit(main());

module.exports = { parseCli, buildManifest, buildReleasePin, listFiles, sha256File, main };
