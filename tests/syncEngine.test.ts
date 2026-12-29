import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { ConfigStore, DEFAULT_SUBFOLDER, normalizeSubfolder } from "../src/main/config";
import { AppLogger } from "../src/main/logger";
import { NetworkDetector } from "../src/main/network";
import { isIgnoredRelativePath, SyncEngine } from "../src/main/syncEngine";
import { NetworkStatus } from "../src/main/types";

class StubNetworkDetector extends NetworkDetector {
  constructor(public stubStatus: NetworkStatus) {
    super();
  }
  public override async getStatus(): Promise<NetworkStatus> {
    return { ...this.stubStatus };
  }
}

function makeTempDir(prefix: string): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

test("Config defaults: syncInLowDataMode is ON and gdriveSubfolder defaults to 'WPS Docs'", () => {
  const dir = makeTempDir("wpssync-cfg-");
  try {
    const store = new ConfigStore(dir);
    const cfg = store.get();
    assert.equal(cfg.syncEnabled, true);
    assert.equal(cfg.syncInLowDataMode, true);
    assert.equal(cfg.launchAtLogin, false);
    assert.equal(cfg.gdriveSubfolder, DEFAULT_SUBFOLDER);
    assert.equal(cfg.gdriveSubfolder, "WPS Docs");

    // Custom nested subfolder normalization
    const updated = store.update({ gdriveSubfolder: " /Work\\Projects/WPS Custom/ " });
    assert.equal(updated.gdriveSubfolder, "Work/Projects/WPS Custom");
    assert.equal(normalizeSubfolder("../..//"), "WPS Docs");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Temp/lock files are ignored correctly", () => {
  assert.equal(isIgnoredRelativePath("~$report.docx"), true);
  assert.equal(isIgnoredRelativePath("sub/folder/.~lock.xlsx"), true);
  assert.equal(isIgnoredRelativePath("draft.tmp"), true);
  assert.equal(isIgnoredRelativePath(".DS_Store"), true);
  assert.equal(isIgnoredRelativePath("project/2026/报告.docx"), false);
});

test("True mirror sync: mirrors folder tree, additions, updates, and deletions into WPS Docs", async () => {
  const base = makeTempDir("wpssync-mirror-");
  try {
    const cfgDir = path.join(base, "cfg");
    const logDir = path.join(base, "logs");
    const wpsDir = path.join(base, "wps");
    const gdriveRoot = path.join(base, "gdrive_root");

    fs.mkdirSync(path.join(wpsDir, "项目A", "子目录1"), { recursive: true });
    fs.mkdirSync(path.join(wpsDir, "空目录"), { recursive: true });
    fs.mkdirSync(gdriveRoot, { recursive: true });

    fs.writeFileSync(path.join(wpsDir, "readme.md"), "hello v1", "utf-8");
    fs.writeFileSync(path.join(wpsDir, "项目A", "子目录1", "方案.docx"), "doc v1", "utf-8");
    fs.writeFileSync(path.join(wpsDir, "项目A", "~$方案.docx"), "lock", "utf-8");

    const store = new ConfigStore(cfgDir);
    store.update({
      localWpsDir: wpsDir,
      gdriveMode: "local_folder",
      gdriveLocalRoot: gdriveRoot,
      gdriveSubfolder: "WPS Docs",
    });

    const logger = new AppLogger(logDir);
    const net = new StubNetworkDetector({
      online: true,
      lowDataMode: false,
      expensive: false,
      source: "test",
      checkedAt: new Date().toISOString(),
    });
    const engine = new SyncEngine(store, logger, net);

    // 1. Initial sync -> files & folder hierarchy created under gdrive_root/WPS Docs
    const ok1 = await engine.syncNow("test_init");
    assert.equal(ok1, true);

    const targetRoot = path.join(gdriveRoot, "WPS Docs");
    assert.equal(fs.readFileSync(path.join(targetRoot, "readme.md"), "utf-8"), "hello v1");
    assert.equal(
      fs.readFileSync(path.join(targetRoot, "项目A", "子目录1", "方案.docx"), "utf-8"),
      "doc v1"
    );
    assert.equal(fs.existsSync(path.join(targetRoot, "空目录")), true);
    assert.equal(fs.existsSync(path.join(targetRoot, "项目A", "~$方案.docx")), false);

    // 2. Modify one file, add a new file, and DELETE one file + one folder locally
    fs.writeFileSync(path.join(wpsDir, "readme.md"), "hello v2 updated!", "utf-8");
    fs.writeFileSync(path.join(wpsDir, "新增文档.txt"), "new file", "utf-8");
    fs.unlinkSync(path.join(wpsDir, "项目A", "子目录1", "方案.docx"));
    fs.rmSync(path.join(wpsDir, "空目录"), { recursive: true, force: true });

    const ok2 = await engine.syncNow("test_changes");
    assert.equal(ok2, true);

    assert.equal(fs.readFileSync(path.join(targetRoot, "readme.md"), "utf-8"), "hello v2 updated!");
    assert.equal(fs.readFileSync(path.join(targetRoot, "新增文档.txt"), "utf-8"), "new file");
    assert.equal(
      fs.existsSync(path.join(targetRoot, "项目A", "子目录1", "方案.docx")),
      false,
      "Deleted file locally must be deleted in Google Drive"
    );
    assert.equal(
      fs.existsSync(path.join(targetRoot, "空目录")),
      false,
      "Deleted folder locally must be deleted in Google Drive"
    );

    // 3. Change subfolder in settings -> mirrors into new custom subfolder
    store.update({ gdriveSubfolder: "Work/My WPS" });
    const ok3 = await engine.syncNow("test_custom_subfolder");
    assert.equal(ok3, true);
    assert.equal(
      fs.readFileSync(path.join(gdriveRoot, "Work", "My WPS", "readme.md"), "utf-8"),
      "hello v2 updated!"
    );

    await engine.stop();
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});

test("Low Data Mode switch: syncs when ON (default) and pauses when OFF", async () => {
  const base = makeTempDir("wpssync-lowdata-");
  try {
    const store = new ConfigStore(path.join(base, "cfg"));
    const logger = new AppLogger(path.join(base, "logs"));
    const wpsDir = path.join(base, "wps");
    const gdriveRoot = path.join(base, "gdrive");
    fs.mkdirSync(wpsDir, { recursive: true });
    fs.mkdirSync(gdriveRoot, { recursive: true });
    fs.writeFileSync(path.join(wpsDir, "a.txt"), "data", "utf-8");

    store.update({
      localWpsDir: wpsDir,
      gdriveLocalRoot: gdriveRoot,
      syncInLowDataMode: true,
    });

    const net = new StubNetworkDetector({
      online: true,
      lowDataMode: true,
      expensive: true,
      source: "test-lowdata",
      checkedAt: new Date().toISOString(),
    });
    const engine = new SyncEngine(store, logger, net);

    // Default ON: still syncs under low data mode
    const syncedOn = await engine.syncNow("test_lowdata_on");
    assert.equal(syncedOn, true);
    assert.equal(fs.existsSync(path.join(gdriveRoot, "WPS Docs", "a.txt")), true);

    // Toggle OFF: pauses under low data mode
    store.update({ syncInLowDataMode: false });
    fs.writeFileSync(path.join(wpsDir, "b.txt"), "blocked", "utf-8");
    const syncedOff = await engine.syncNow("test_lowdata_off");
    assert.equal(syncedOff, false);
    assert.equal(engine.getSnapshot().status, "paused_low_data");
    assert.equal(fs.existsSync(path.join(gdriveRoot, "WPS Docs", "b.txt")), false);

    // Master sync switch OFF: pauses immediately
    store.update({ syncEnabled: false, syncInLowDataMode: true });
    const syncedPaused = await engine.syncNow("test_master_off");
    assert.equal(syncedPaused, false);
    assert.equal(engine.getSnapshot().status, "paused");

    await engine.stop();
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});
