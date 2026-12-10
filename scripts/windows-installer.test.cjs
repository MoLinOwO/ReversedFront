const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const { packagingConfig } = require('./bundle.cjs');

const project = path.resolve(__dirname, '..');
const nsis = path.join(process.env.LOCALAPPDATA || '', '.cargo-packager/NSIS');
const packagerCli = require.resolve('@crabnebula/packager/packager.js');
const literal = value => value.replaceAll('$', () => '$$');

test('NSIS upgrades a synthetic 3.4.0 install in place through the legacy /D interface', {
  skip: process.platform !== 'win32', timeout: 300000
}, t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'rf-installer-upgrade-test-'));
  const id = randomUUID();
  const productName = 'RF Installer Regression ' + id;
  const publisher = 'RF Test ' + id;
  const binaryName = 'rf-upgrade-fixture-' + id;
  const installDir = path.join(root, 'profile with spaces', 'ReversedFront');
  const uninstallKey = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\' + productName;
  const productKey = 'HKCU\\Software\\' + publisher + '\\' + productName;
  t.after(() => {
    spawnSync('reg.exe', ['delete', uninstallKey, '/f'], { windowsHide: true });
    spawnSync('reg.exe', ['delete', productKey, '/f'], { windowsHide: true });
    assert.equal(path.dirname(path.resolve(root)), path.resolve(os.tmpdir()));
    fs.rmSync(root, { recursive: true, force: true });
  });

  const template = fs.readFileSync(path.join(project, 'scripts/windows-installer.nsi'), 'utf8');
  const silentTemplate = template
    .replace('Name "${PRODUCTNAME}"', 'Name "${PRODUCTNAME}"\nSilentInstall silent')
    .replace('StrCpy $INSTDIR "$LOCALAPPDATA\\${PRODUCTNAME}"', 'StrCpy $INSTDIR "' + installDir + '"');
  assert.ok(silentTemplate !== template && !silentTemplate.includes('$LOCALAPPDATA\\${PRODUCTNAME}'),
    'The synthetic product must default to its temporary install directory');
  const templatePath = path.join(root, 'installer-test.nsi');
  fs.writeFileSync(templatePath, silentTemplate);

  function buildInstaller(version, payload) {
    const binariesDir = path.join(root, 'build', version);
    const outDir = path.join(root, 'packages', version);
    fs.mkdirSync(binariesDir, { recursive: true });
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(binariesDir, binaryName + '.exe'), payload);
    const configPath = path.join(root, 'packager-' + version + '.json');
    fs.writeFileSync(configPath, JSON.stringify({
      name: 'rf-installer-regression', productName, version,
      identifier: 'com.reversedfront.installer-regression',
      description: 'Synthetic NSIS upgrade regression', publisher,
      binariesDir, binaries: [{ path: binaryName, main: true }],
      outDir, formats: ['nsis'], icons: [], resources: [],
      nsis: { installMode: 'currentUser', template: templatePath }
    }, null, 2));

    const packaged = spawnSync(process.execPath, [packagerCli, '--config', configPath], {
      cwd: root,
      env: { ...process.env, NSISDIR: nsis },
      encoding: 'utf8', windowsHide: true, timeout: 240000
    });
    assert.ifError(packaged.error);
    assert.equal(packaged.status, 0, packaged.stdout + packaged.stderr);
    const installers = fs.readdirSync(outDir).filter(name => name.endsWith('.exe'));
    assert.equal(installers.length, 1, 'cargo-packager must produce exactly one synthetic NSIS installer');
    return path.join(outDir, installers[0]);
  }

  function install(installer, args) {
    // SilentInstall and /NS are test-only: avoid UI automation and host shortcuts.
    const result = spawnSync(installer, args, {
      encoding: 'utf8', windowsHide: true, timeout: 60000
    });
    assert.ifError(result.error);
    assert.equal(result.status, 0, result.stdout + result.stderr);
  }

  const oldInstaller = buildInstaller('3.4.0', 'synthetic version 3.4.0');
  install(oldInstaller, ['/NS']);
  assert.equal(fs.readFileSync(path.join(installDir, binaryName + '.exe'), 'utf8'), 'synthetic version 3.4.0');
  const oldRegistry = spawnSync('reg.exe', ['query', uninstallKey], { encoding: 'utf8', windowsHide: true });
  assert.ifError(oldRegistry.error);
  assert.equal(oldRegistry.status, 0, oldRegistry.stderr);
  assert.match(oldRegistry.stdout, /DisplayVersion\s+REG_SZ\s+3\.4\.0/i);
  assert.ok(oldRegistry.stdout.toLowerCase().includes(installDir.toLowerCase()),
    'The synthetic 3.4.0 registry entry must record its temporary install directory');
  fs.writeFileSync(path.join(installDir, 'user-data.keep'), 'preserve across upgrade');

  const newInstaller = buildInstaller('3.4.1', 'synthetic version 3.4.1');
  // /D is the final argument, matching the invocation made by the old 3.4.0 updater.
  install(newInstaller, ['/NS', '/D=' + installDir]);
  assert.equal(fs.readFileSync(path.join(installDir, binaryName + '.exe'), 'utf8'), 'synthetic version 3.4.1');
  assert.equal(fs.readFileSync(path.join(installDir, 'user-data.keep'), 'utf8'), 'preserve across upgrade');

  const registry = spawnSync('reg.exe', ['query', uninstallKey], { encoding: 'utf8', windowsHide: true });
  assert.ifError(registry.error);
  assert.equal(registry.status, 0, registry.stderr);
  assert.match(registry.stdout, /DisplayVersion\s+REG_SZ\s+3\.4\.1/i);
  assert.ok(registry.stdout.toLowerCase().includes(installDir.toLowerCase()),
    'NSIS registry data must continue to point to the same synthetic install directory');
});

// Run the actual generated NSIS section with a harmless prerequisite script.
// This catches runtime string truncation, which successful compilation cannot detect.
for (const exitCode of [0, 17, 'installed runtime']) {
  test('NSIS executes a complete embedded script and handles exit ' + exitCode, { skip: process.platform !== 'win32' }, t => {
    assert.ok(fs.existsSync(path.join(nsis, 'makensis.exe')), 'Run Windows bundling first to install the pinned NSIS compiler');
    const productionScript = fs.readFileSync(path.join(project, 'scripts/install-webview2.ps1'), 'utf8');
    if (typeof exitCode === 'string') {
      // Check only the existing-runtime branch before exercising the real script; never install WebView2 during tests.
      const detection = productionScript.split('$bootstrapRoot =')[0] + '\r\nexit 77';
      const powershell = path.join(process.env.WINDIR, 'SysWOW64/WindowsPowerShell/v1.0/powershell.exe');
      const probe = spawnSync(powershell, ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(detection, 'utf16le').toString('base64')], { windowsHide: true, timeout: 15000 });
      assert.ifError(probe.error);
      if (probe.status === 77) { t.skip('WebView2 is not installed; do not change the host runtime'); return; }
      assert.equal(probe.status, 0, 'Existing-runtime detection must succeed before running the real prerequisite');
    }
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'rf-installer-test-'));
    t.after(() => {
      assert.equal(path.dirname(path.resolve(root)), path.resolve(os.tmpdir()));
      fs.rmSync(root, { recursive: true, force: true });
    });
    const fixture = path.join(root, 'setup $ with spaces');
    fs.mkdirSync(path.join(fixture, 'scripts'), { recursive: true });
    fs.copyFileSync(path.join(project, 'packager.json'), path.join(fixture, 'packager.json'));
    const completed = path.join(root, 'script-complete.txt');
    const installed = path.join(root, 'main-section.txt');
    const script = typeof exitCode === 'string' ? productionScript : '# ' + 'long script '.repeat(1000) + '\r\n' +
      "[IO.File]::WriteAllText('" + completed.replaceAll("'", "''") + "', 'complete')\r\nexit " + exitCode + '\r\n';
    fs.writeFileSync(path.join(fixture, 'scripts/install-webview2.ps1'), script);
    const config = packagingConfig(fixture, {}, 'win32');
    const command = config.nsis.preinstallSection.split('\n').find(line => line.startsWith('nsExec::'));
    assert.ok(command.length < 500, 'Leave room for expanded system and temporary paths in the NSIS string buffer');
    const exe = path.join(root, 'prerequisite.exe');
    const source = path.join(root, 'prerequisite.nsi');
    fs.writeFileSync(source, '\ufeff' + [
      'Unicode true', 'Name "ReversedFront prerequisite regression"',
      'OutFile "' + literal(exe) + '"', 'RequestExecutionLevel user', 'SilentInstall silent',
      config.nsis.preinstallSection,
      'Section Main', 'FileOpen $2 "' + literal(installed) + '" w',
      'FileWrite $2 "installed"', 'FileClose $2', 'SectionEnd'
    ].join('\n'));
    const compiled = spawnSync(path.join(nsis, 'makensis.exe'), ['/V2', source], {
      env: { ...process.env, NSISDIR: nsis }, encoding: 'utf8', windowsHide: true, timeout: 30000
    });
    assert.ifError(compiled.error);
    assert.equal(compiled.status, 0, compiled.stdout + compiled.stderr);
    const ran = spawnSync(exe, ['/S'], { encoding: 'utf8', windowsHide: true, timeout: 30000 });
    assert.ifError(ran.error);
    assert.equal(ran.status, exitCode === 17 ? 1 : 0, ran.stdout + ran.stderr);
    if (typeof exitCode === 'number') assert.equal(fs.readFileSync(completed, 'utf8'), 'complete');
    assert.equal(fs.existsSync(installed), exitCode !== 17, 'A failed prerequisite must prevent the main installation section');
  });
}
