// The browser build's file and autosave JavaScript, taken from the Rust
// source that ships it and run against small stand-ins for the browser APIs.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { beforeEach, test } from "node:test";

const rust = readFileSync(new URL("../../crates/supersolid-app/src/platform/web.rs", import.meta.url), "utf8");
const [, source] = rust.match(/inline_js = r#"\n([\s\S]*?)\n"#\)\]/);

// The module forgets a download's URL a minute later. Do not wait for that.
const schedule = globalThis.setTimeout;
globalThis.setTimeout = (run, delay) => {
  const timer = schedule(run, delay);
  return delay > 1000 ? timer.unref() : timer;
};

let pages = 0;
/** A fresh copy of the module, as after opening the page in another tab. */
const openPage = () => import(`data:text/javascript,${encodeURIComponent(`${source}\n// page ${++pages}`)}`);

/** The Web Locks of the tabs that are open. */
const held = new Set();
Object.defineProperty(globalThis, "navigator", { configurable: true, value: { locks: {
  request: (name, run) => { held.add(name); return run(); },
  query: async () => ({ held: [...held].map((name) => ({ name })), pending: [] }),
} } });
const closeTabs = () => held.clear();

const text = (bytes) => new TextDecoder().decode(bytes);
const bytes = (value) => new TextEncoder().encode(value);

/** IndexedDB as far as the module uses it. `records` outlives a page. */
function fakeIndexedDb(records) {
  const later = (run) => setTimeout(run, 0);
  return {
    failure: null,
    open() {
      const request = {};
      later(() => {
        request.result = { close() {}, transaction: (_, mode) => transaction(this, mode) };
        request.onsuccess();
      });
      return request;
    },
  };
  function transaction(database, mode) {
    const changes = new Map();
    const read = (key) => (changes.has(key) ? changes.get(key) : records.get(key));
    const queue = [];
    const enqueue = (run) => {
      const request = {};
      queue.push(() => {
        request.result = run();
        request.onsuccess?.();
      });
      return request;
    };
    const self = {
      error: null,
      objectStore: () => ({
        get: (key) => enqueue(() => structuredClone(read(key))),
        getAllKeys: () => enqueue(() =>
          [...new Set([...records.keys(), ...changes.keys()])].filter((key) => read(key) !== undefined).sort()),
        put: (value, key) => {
          assert.equal(mode, "readwrite");
          return enqueue(() => { changes.set(key, structuredClone(value)); });
        },
        delete: (key) => {
          assert.equal(mode, "readwrite");
          return enqueue(() => { changes.set(key, undefined); });
        },
      }),
    };
    const step = () => {
      const next = queue.shift();
      if (next) {
        next();
        return later(step);
      }
      if (database.failure) {
        self.error = new Error(database.failure);
        return self.onabort?.();
      }
      for (const [key, value] of changes) {
        if (value === undefined) records.delete(key);
        else records.set(key, value);
      }
      self.oncomplete();
    };
    later(step);
    return self;
  }
}

/** A file on disk: its folder is hidden from the page. */
class FakeFile {
  constructor(name, content) {
    this.name = name;
    this.content = content;
  }
  handle() {
    const file = this;
    return {
      file,
      name: file.name,
      getFile: async () => new File([file.content], file.name),
      isSameEntry: async (other) => other.file === file,
      queryPermission: async () => "granted",
      createWritable: async () => ({
        write: async (data) => { file.content = text(data); },
        close: async () => {},
      }),
    };
  }
}

let records;
let downloads;
beforeEach(() => {
  records = new Map();
  downloads = [];
  closeTabs();
  globalThis.indexedDB = fakeIndexedDb(records);
  delete globalThis.supersolidFiles;
  delete globalThis.showOpenFilePicker;
  delete globalThis.showSaveFilePicker;
  URL.createObjectURL = (blob) => blob;
  globalThis.document = {
    body: { append() {} },
    getElementById: () => null,
    createElement: () => ({
      style: {},
      remove() {},
      click() { downloads.push(this.download); },
    }),
  };
});

const pick = async (page, file) => {
  globalThis.showOpenFilePicker = async () => [file.handle()];
  return page.ss_pick_file(".supersolid");
};
const write = (page, path, content) => page.ss_write_file(path, path.split("/").at(-1), bytes(content), "text/plain");

test("saving writes to the file that is open, not to another one of the same name", async () => {
  const page = await openPage();
  const first = new FakeFile("part.supersolid", "one");
  const second = new FakeFile("part.supersolid", "two");
  const opened = await pick(page, first);
  assert.equal(opened.path, "part.supersolid");
  assert.equal(text(opened.bytes), "one");
  // Picked, but it does not open, so the Studio stays on the first file.
  const other = await pick(page, second);
  assert.notEqual(other.path, opened.path);
  assert.match(other.path, /\/part\.supersolid$/);
  await write(page, opened.path, "one, edited");
  assert.equal(first.content, "one, edited");
  assert.equal(second.content, "two");
  await write(page, other.path, "two, edited");
  assert.equal(second.content, "two, edited");
  // The same file again is the same path.
  assert.equal((await pick(page, first)).path, opened.path);
  assert.equal((await pick(page, second)).path, other.path);
});

test("a save picker that is dropped does not redirect later saves", async () => {
  const page = await openPage();
  const open = new FakeFile("part.supersolid", "one");
  const { path } = await pick(page, open);
  const copy = new FakeFile("part.supersolid", "");
  globalThis.showSaveFilePicker = async () => copy.handle();
  const chosen = await page.ss_choose_save("part.supersolid");
  assert.notEqual(chosen, path);
  await write(page, path, "edited");
  assert.deepEqual([open.content, copy.content], ["edited", ""]);
  await write(page, chosen, "copied");
  assert.equal(copy.content, "copied");
});

test("a downloaded file keeps its path when another one of the same name is picked", async () => {
  const page = await openPage();
  const project = await page.ss_choose_save("part.supersolid");
  const other = new FakeFile("part.supersolid", "other");
  await pick(page, other);
  await write(page, project, "project");
  assert.equal(other.content, "other");
  assert.deepEqual(downloads, ["part.supersolid"]);
});

test("without a picker a save is downloaded, never written to the open file", async () => {
  const page = await openPage();
  const open = new FakeFile("part.supersolid", "one");
  await pick(page, open);
  const chosen = await page.ss_choose_save("part.supersolid");
  await write(page, chosen, "edited");
  assert.equal(open.content, "one");
  assert.deepEqual(downloads, ["part.supersolid"]);
  // Downloads can share a name: there is no file to confuse.
  assert.equal(await page.ss_choose_save("new.supersolid"), "new.supersolid");
  assert.equal(await page.ss_choose_save("new.supersolid"), "new.supersolid");
});

test("the unsaved mark comes back with the session", async () => {
  const page = await openPage();
  for (const unsaved of [true, false]) {
    await page.ss_session_store(bytes("scene"), "bracket", unsaved);
    const session = await (await openPage()).ss_session_load();
    assert.deepEqual([session.name, session.unsaved, text(session.bytes)], ["bracket", unsaved, "scene"]);
  }
  // Saving to a file changes the mark, not the scene.
  await page.ss_session_store(bytes("scene"), "Untitled", true);
  assert.equal(await page.ss_session_store_view(bytes("view"), "bracket", false), true);
  const session = await (await openPage()).ss_session_load();
  assert.deepEqual([session.name, session.unsaved], ["bracket", false]);
});

test("a session stored before the mark existed counts as unsaved", async () => {
  records.set("scene", { bytes: bytes("old"), name: "Untitled", saved: 1 });
  const session = await (await openPage()).ss_session_load();
  assert.equal(session.unsaved, true);
  assert.equal(session.view, null);
});

test("a view goes with the session it was stored after", async () => {
  const page = await openPage();
  assert.equal(await page.ss_session_store_view(bytes("view"), "a", true), false, "there is no session yet");
  await page.ss_session_store(bytes("first"), "a", true);
  await page.ss_session_store_view(bytes("first view"), "a", true);
  let session = await (await openPage()).ss_session_load();
  assert.equal(text(session.view), "first view");
  assert.equal(text(records.get("scene").bytes), "first");

  await new Promise((resolve) => setTimeout(resolve, 5));
  const otherTab = await openPage();
  await otherTab.ss_session_store(bytes("second"), "b", true);
  assert.equal(await page.ss_session_store_view(bytes("first view"), "a", true), false);
  session = await (await openPage()).ss_session_load();
  assert.deepEqual([text(session.bytes), session.name, session.view], ["second", "b", null]);
});

const keptApart = () => [...records].filter(([key]) => key.startsWith("tab-")).map(([, session]) => text(session.bytes));

test("an edit in one tab keeps the unsaved work of another one apart", async () => {
  const first = await openPage();
  await first.ss_session_store(bytes("both"), "a", true);
  const second = await openPage();
  await second.ss_session_load();
  await second.ss_session_store(bytes("both, precious"), "b", true);
  assert.deepEqual(keptApart(), [], "the second tab had read what it replaced");

  // Turning the view in the first tab writes nothing. An edit does.
  assert.equal(await first.ss_session_store_view(bytes("view"), "a", true), false);
  assert.equal(text(records.get("scene").bytes), "both, precious");
  await first.ss_session_store(bytes("both, edited"), "a", true);
  assert.deepEqual(keptApart(), ["both, precious"]);

  // One copy for each tab, however often they take turns.
  for (const turn of ["one", "two", "three"]) {
    await second.ss_session_store(bytes(`second, ${turn}`), "b", true);
    assert.equal(keptApart().length, 1);
    await first.ss_session_store(bytes(`first, ${turn}`), "a", true);
    assert.deepEqual(keptApart(), [`second, ${turn}`]);
  }

  // It is offered once the tab is closed, to one page only.
  assert.equal(await (await openPage()).ss_session_take_replaced(), null, "that tab is still open");
  closeTabs();
  const later = await openPage();
  assert.equal(text((await later.ss_session_load()).bytes), "first, three");
  const offered = await later.ss_session_take_replaced();
  assert.deepEqual([offered.name, text(offered.bytes)], ["b", "second, three"]);
  assert.equal(await later.ss_session_take_replaced(), null);
  assert.equal(text(records.get(`unopened-${offered.saved}`).bytes), "second, three", "a copy stays");
});

test("a tab that opened before there was a session does not write over one", async () => {
  const first = await openPage();
  assert.equal(await first.ss_session_load(), null);
  const second = await openPage();
  await second.ss_session_store(bytes("precious"), "b", true);
  await first.ss_session_store(bytes("edited"), "a", true);
  assert.deepEqual(keptApart(), ["precious"]);
});

test("another tab's session that a file has is not kept apart", async () => {
  const first = await openPage();
  await first.ss_session_store(bytes("one"), "a", true);
  const second = await openPage();
  await second.ss_session_store(bytes("two"), "b", true);
  assert.deepEqual(keptApart(), ["one"]);
  // Saved to a file, which changes the mark and the name alone.
  await second.ss_session_store_view(bytes("view"), "bracket", false);
  await first.ss_session_store(bytes("three"), "a", true);
  assert.deepEqual(keptApart(), []);
});

test("a session set aside survives later saves and later failures", async () => {
  records.set("scene", { bytes: bytes("from a newer page"), name: "bracket", saved: 41 });
  const page = await openPage();
  await page.ss_session_load();
  await page.ss_session_set_aside();
  await page.ss_session_store(bytes("startup scene"), "Untitled", false);
  records.get("scene").saved = 42;
  await page.ss_session_set_aside();
  const kept = [...records.keys()].filter((key) => key.startsWith("unopened-"));
  assert.equal(kept.length, 2);
  assert.equal(text(records.get("unopened-41").bytes), "from a newer page");
});

test("a write the browser aborts is reported", { timeout: 2000 }, async () => {
  const page = await openPage();
  indexedDB.failure = "the disk is full";
  await assert.rejects(page.ss_session_store(bytes("scene"), "a", true), /the disk is full/);
  indexedDB.failure = null;
  assert.equal(await page.ss_session_load(), null);
});
