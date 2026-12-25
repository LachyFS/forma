//! Browser implementations. The page has no file system, so files the user
//! picks are read into memory under their names ([`read_file`]), and files
//! the Studio writes go to a file handle chosen with the File System Access
//! API (Chrome, Edge) or, failing that, to a download ([`write_file`]).
//! Preferences live in `localStorage` and the autosave in IndexedDB.
//!
//! `scripts/tests/web-platform.test.mjs` runs the JavaScript below in Node.
use anyhow::{Context as _, Result};
use futures::channel::oneshot;
use gpui::{App, PathPromptOptions, Task};
use js_sys::{Promise, Reflect, Uint8Array};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use supersolid_core::{GltfExport, GltfExportOptions, GltfImport, Scene};
use supersolid_render::Backend;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

pub(crate) use web_time::Instant;

#[wasm_bindgen(inline_js = r#"
// The files of this tab by the path the Studio knows them under, with the
// File System Access handle a later Save writes back to, or null for a file
// that came without one and is downloaded.
const handles = new Map();
// The path for a file: its name, in a numbered folder while that name stands
// for another file. The browser hides the real folder, so two files called
// part.supersolid look alike, and saving one must not write over the other.
async function claimPath(name, handle) {
  for (let number = 1; ; number += 1) {
    const path = number === 1 ? name : `${number}/${name}`;
    const known = handles.get(path);
    const same = handle && known ? await handle.isSameEntry(known) : handle === known;
    if (known === undefined || same) {
      handles.set(path, handle);
      return path;
    }
  }
}
const files = (globalThis.supersolidFiles ??= { written: [] });
// Pages (and tests) can set supersolidFiles.download = true to skip the
// File System Access pickers and use a file input and downloads instead.
const fsAccess = (name) => !files.download && typeof globalThis[name] === "function";

export async function ss_pick_file(accept) {
  if (fsAccess("showOpenFilePicker")) {
    const extensions = accept.split(",").filter((item) => item.startsWith("."));
    try {
      const [handle] = await showOpenFilePicker(extensions.length
        ? { types: [{ description: "Supported files", accept: { "application/octet-stream": extensions } }] }
        : {});
      const file = await handle.getFile();
      const bytes = new Uint8Array(await file.arrayBuffer());
      return { path: await claimPath(file.name, handle), bytes };
    } catch (error) {
      if (error.name === "AbortError") return null;
      console.warn("Supersolid: the file picker failed, using a file input instead:", error);
    }
  }
  return new Promise((resolve, reject) => {
    let input = document.getElementById("supersolid-file-input");
    if (!input) {
      input = document.createElement("input");
      input.type = "file";
      input.id = "supersolid-file-input";
      input.style.display = "none";
      document.body.append(input);
    }
    input.accept = accept;
    input.value = "";
    input.onchange = async () => {
      const file = input.files && input.files[0];
      if (!file) return resolve(null);
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        resolve({ path: await claimPath(file.name, null), bytes });
      } catch (error) {
        reject(error);
      }
    };
    input.oncancel = () => resolve(null);
    input.click();
  });
}

export async function ss_choose_save(suggested) {
  if (fsAccess("showSaveFilePicker")) {
    const dot = suggested.lastIndexOf(".");
    const extension = dot > 0 ? suggested.slice(dot) : "";
    try {
      const handle = await showSaveFilePicker({
        suggestedName: suggested,
        ...(extension ? { types: [{ description: extension.slice(1).toUpperCase() + " file", accept: { "application/octet-stream": [extension] } }] } : {}),
      });
      return await claimPath(handle.name, handle);
    } catch (error) {
      if (error.name === "AbortError") return null;
      console.warn("Supersolid: the save picker failed, downloading instead:", error);
    }
  }
  return await claimPath(suggested, null);
}

// Resolves to { how: "file" | "download", problem }: `problem` says why a
// file chosen with the picker was downloaded instead of written in place.
// Tests can set supersolidFiles.failWrites to a message to make writes fail.
export async function ss_write_file(path, name, view, mime) {
  // `view` looks into WebAssembly memory: copy before the first await.
  const bytes = new Uint8Array(view);
  if (files.failWrites) throw new Error(String(files.failWrites));
  const handle = handles.get(path);
  let problem = null;
  if (handle) {
    try {
      if (handle.queryPermission && (await handle.queryPermission({ mode: "readwrite" })) !== "granted" &&
          (await handle.requestPermission({ mode: "readwrite" })) !== "granted") {
        throw new Error("write permission was not granted");
      }
      const writable = await handle.createWritable();
      await writable.write(bytes);
      await writable.close();
      files.written.push({ name, bytes: bytes.length, how: "file" });
      return { how: "file", problem };
    } catch (error) {
      console.warn(`Supersolid could not write ${name} in place, downloading it instead:`, error);
      problem = String(error?.message ?? error);
    }
  }
  const url = URL.createObjectURL(new Blob([bytes], { type: mime }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.style.display = "none";
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
  files.written.push({ name, bytes: bytes.length, how: "download" });
  return { how: "download", problem };
}

function database() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("supersolid", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("autosave");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

// Run `work` on the autosave store and resolve to the results of the requests
// it returns, once the browser has committed them.
async function inStore(mode, work) {
  const db = await database();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction("autosave", mode);
      const requests = work(transaction.objectStore("autosave"));
      transaction.oncomplete = () => resolve(requests.map((request) => request.result));
      // A full disk aborts the transaction without an error event.
      transaction.onerror = transaction.onabort = () =>
        reject(transaction.error ?? new Error("the browser stopped the write"));
    });
  } finally {
    db.close();
  }
}

// "scene" holds the last whole session, "view" the camera, name and unsaved
// mark it has had since. A view belongs to the session it was written after
// (`of`): another tab can have replaced that one. "tab-" and the id of a tab
// hold the session of that tab which another one has replaced.
let current = null;

// This tab, until the page is reloaded. It holds a lock for as long as it is
// open, which tells the others that its work is still on screen.
const tab = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
const lockOf = (tab) => `supersolid-tab-${tab}`;
globalThis.navigator?.locks?.request(lockOf(tab), () => new Promise(() => {})).catch(() => {});

export async function ss_session_load() {
  const [session, view] = await inStore("readonly", (store) => [store.get("scene"), store.get("view")]);
  if (!session) return null;
  current = session.saved;
  const latest = view?.of === session.saved ? view : session;
  return {
    bytes: session.bytes,
    name: latest.name,
    // Sessions stored before there was a mark may have no file behind them.
    unsaved: latest.unsaved ?? true,
    view: latest === view ? (view.bytes ?? null) : null,
  };
}

// Replace the stored session. One that this page has not read or written is
// the work of another tab, and is kept apart unless a file has it.
export async function ss_session_store(memory, name, unsaved) {
  const session = { bytes: new Uint8Array(memory), name, unsaved, saved: Date.now(), tab };
  await inStore("readwrite", (store) => {
    const last = store.get("scene");
    const view = store.get("view");
    view.onsuccess = () => {
      const other = last.result;
      // The time also tells sessions apart, so no two may share it.
      if (other) session.saved = Math.max(session.saved, other.saved + 1);
      if (other && other.saved !== current) {
        const latest = view.result?.of === other.saved ? view.result : other;
        if (latest.unsaved ?? true) {
          store.put({ ...other, name: latest.name }, `tab-${other.tab ?? other.saved}`);
        }
      }
      store.put(session, "scene");
      store.put({ of: session.saved, name, unsaved }, "view");
      // What another tab kept of this one is out of date now.
      store.delete(`tab-${tab}`);
    };
    return [];
  });
  current = session.saved;
}

// Resolves to false, writing nothing, when the stored session is not the one
// this page read or wrote last.
export async function ss_session_store_view(memory, name, unsaved) {
  const view = { of: current, bytes: new Uint8Array(memory), name, unsaved };
  let written = false;
  await inStore("readwrite", (store) => {
    const last = store.get("view");
    last.onsuccess = () => {
      if (current === null || last.result?.of !== current) return;
      store.put(view, "view");
      written = true;
    };
    return [];
  });
  return written;
}

// The last work of a tab that is closed now, if another tab's session has
// replaced it. It moves to the sessions set aside, so it comes up only once.
export async function ss_session_take_replaced() {
  const held = (await globalThis.navigator?.locks?.query())?.held ?? [];
  const open = new Set(held.map((lock) => lock.name));
  let session = null;
  await inStore("readwrite", (store) => {
    const keys = store.getAllKeys();
    keys.onsuccess = () => {
      const key = keys.result.findLast((key) => key.startsWith("tab-") && !open.has(lockOf(key.slice(4))));
      if (!key) return;
      const replaced = store.get(key);
      replaced.onsuccess = () => {
        session = replaced.result;
        store.put(session, `unopened-${session.saved}`);
        store.delete(key);
      };
    };
    return [];
  });
  return session;
}

// Keep a copy of the stored session that later saves leave alone. Each
// session gets its own key, so one that fails later replaces no earlier one.
export async function ss_session_set_aside() {
  await inStore("readwrite", (store) => {
    const session = store.get("scene");
    session.onsuccess = () => {
      if (session.result) store.put(session.result, `unopened-${session.result.saved}`);
    };
    return [];
  });
}
"#)]
extern "C" {
    fn ss_pick_file(accept: &str) -> Promise;
    fn ss_choose_save(suggested: &str) -> Promise;
    fn ss_write_file(path: &str, name: &str, bytes: &[u8], mime: &str) -> Promise;
    fn ss_session_load() -> Promise;
    fn ss_session_store(bytes: &[u8], name: &str, unsaved: bool) -> Promise;
    fn ss_session_store_view(bytes: &[u8], name: &str, unsaved: bool) -> Promise;
    fn ss_session_take_replaced() -> Promise;
    fn ss_session_set_aside() -> Promise;
}

thread_local! {
    /// Files the user picked, by the path the Studio knows them under.
    static FILES: RefCell<HashMap<PathBuf, Vec<u8>>> = RefCell::new(HashMap::new());
    /// Where [`write_file`] reports writes that failed after it returned.
    static WRITE_PROBLEMS: RefCell<Option<async_channel::Sender<WriteProblem>>> =
        const { RefCell::new(None) };
}

/// A write that did not go as asked.
pub(crate) struct WriteProblem {
    pub message: String,
    /// The file nothing was written to, not even as a download.
    pub lost: Option<PathBuf>,
}

/// Saves and exports that failed, or that were downloaded because the chosen
/// file could not be written. [`write_file`] returns before the browser
/// finishes writing, so these arrive later; the Studio shows them in its
/// status bar. Only the latest receiver gets them.
pub(crate) fn write_problems() -> async_channel::Receiver<WriteProblem> {
    let (sender, receiver) = async_channel::unbounded();
    WRITE_PROBLEMS.with(|slot| *slot.borrow_mut() = Some(sender));
    receiver
}

fn report_write_problem(message: String, lost: Option<PathBuf>) {
    web_sys::console::warn_1(&message.as_str().into());
    WRITE_PROBLEMS.with(|slot| {
        if let Some(sender) = slot.borrow().as_ref() {
            let _ = sender.try_send(WriteProblem { message, lost });
        }
    });
}

/// Text in the browser is rasterized by swash rather than Core Text, which
/// draws Inter heavier: upstream's settings leave panel text with about 80%
/// of the native app's ink. Unhinted outlines (Core Text does not hint
/// either) emboldened by 0.12 logical pixels match it; this was the closest
/// of the settings compared against a native capture of the same window
/// (ink within 1% for panel labels, gamma and contrast left at GPUI's
/// defaults).
pub(crate) fn tune_text() {
    gpui_renderer_wgpu::set_text_tuning(gpui_renderer_wgpu::TextTuning {
        hinting: false,
        embolden: 0.12,
        gamma: None,
        grayscale_contrast: None,
    });
}

/// The browser has no smoke harness.
pub(crate) fn smoke_session() -> bool {
    false
}

/// A save becomes a download or goes through the browser's own picker, which
/// asks before it replaces a file.
pub(crate) fn file_exists(_: &Path) -> bool {
    false
}

/// There is no process id in a page; nothing relies on its value.
pub(crate) fn process_id() -> u32 {
    0
}

fn js_message(error: &JsValue) -> String {
    Reflect::get(error, &"message".into())
        .ok()
        .and_then(|message| message.as_string())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

/// What a file input should accept, from the prompt the Studio shows.
fn accept_for(prompt: &str) -> &'static str {
    let prompt = prompt.to_ascii_lowercase();
    if prompt.contains("gltf") {
        ".gltf,.glb"
    } else if prompt.contains("step") {
        ".step,.stp"
    } else if prompt.contains("stl") {
        ".stl"
    } else if prompt.contains("obj") {
        ".obj"
    } else if prompt.contains("hdr") {
        ".hdr"
    } else if prompt.contains("texture") {
        ".png,.jpg,.jpeg"
    } else if prompt.contains("project") {
        ".supersolid,.forma,.mallow,.json"
    } else {
        ""
    }
}

/// Open the browser's file picker. The chosen file is read into memory and
/// reported as a path made of its name, which [`read_file`] then serves. The
/// path also has a folder when the name alone means another file.
pub(crate) fn prompt_for_paths(
    _cx: &mut App,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
    let (sender, receiver) = oneshot::channel();
    let accept = accept_for(options.prompt.as_deref().unwrap_or_default());
    let promise = ss_pick_file(accept);
    wasm_bindgen_futures::spawn_local(async move {
        let result = match JsFuture::from(promise).await {
            Ok(value) if value.is_null() || value.is_undefined() => Ok(None),
            Ok(value) => (|| {
                let path = Reflect::get(&value, &"path".into())
                    .ok()
                    .and_then(|path| path.as_string())
                    .context("the browser returned a file without a name")?;
                let bytes = Reflect::get(&value, &"bytes".into())
                    .map_err(|_| anyhow::anyhow!("the browser returned no file contents"))?;
                let bytes = Uint8Array::new(&bytes).to_vec();
                let path = PathBuf::from(path);
                FILES.with(|files| files.borrow_mut().insert(path.clone(), bytes));
                Ok(Some(vec![path]))
            })(),
            Err(error) => Err(anyhow::anyhow!(js_message(&error))),
        };
        let _ = sender.send(result);
    });
    receiver
}

/// Choose where a file will be saved: a file handle from the save picker
/// where the browser has one, otherwise a download under the suggested name.
pub(crate) fn prompt_for_new_path(
    _cx: &mut App,
    _directory: &Path,
    suggested_name: Option<&str>,
) -> oneshot::Receiver<Result<Option<PathBuf>>> {
    let (sender, receiver) = oneshot::channel();
    let promise = ss_choose_save(suggested_name.unwrap_or("Untitled"));
    wasm_bindgen_futures::spawn_local(async move {
        let result = match JsFuture::from(promise).await {
            Ok(value) => Ok(value.as_string().map(PathBuf::from)),
            Err(error) => Err(anyhow::anyhow!(js_message(&error))),
        };
        let _ = sender.send(result);
    });
    receiver
}

fn not_found(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!(
            "{} was not opened in this tab; choose it with a file picker",
            super::shown_path(path)
        ),
    )
}

/// A file the user picked in this tab.
pub(crate) fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    FILES
        .with(|files| files.borrow().get(path).cloned())
        .ok_or_else(|| not_found(path))
}

pub(crate) fn file_len(path: &Path) -> std::io::Result<u64> {
    FILES
        .with(|files| files.borrow().get(path).map(|bytes| bytes.len() as u64))
        .ok_or_else(|| not_found(path))
}

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("obj") | Some("step") | Some("stp") => "text/plain",
        Some("stl") => "model/stl",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        _ => "application/octet-stream",
    }
}

/// Save `bytes` to the handle chosen for `path`, or download them. The write
/// finishes asynchronously; failures go to [`write_problems`].
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled")
        .to_owned();
    let promise = ss_write_file(&path.to_string_lossy(), &name, bytes, mime_for(path));
    let path = path.to_path_buf();
    wasm_bindgen_futures::spawn_local(async move {
        match JsFuture::from(promise).await {
            Ok(written) => {
                let problem = Reflect::get(&written, &"problem".into())
                    .ok()
                    .and_then(|problem| problem.as_string());
                if let Some(problem) = problem {
                    report_write_problem(
                        format!(
                            "Could not write {name} in place ({problem}); downloaded it instead"
                        ),
                        None,
                    );
                }
            }
            Err(error) => {
                let message = format!("Could not save {name}: {}", js_message(&error));
                report_write_problem(message, Some(path));
            }
        }
    });
    Ok(())
}

/// Scene file I/O by path, for the browser: the same calls the Studio makes
/// natively, answered with `supersolid-core`'s byte APIs and the files above.
pub(crate) trait SceneFiles: Sized {
    fn load_with_notes(path: &Path) -> Result<(Self, Vec<String>)>;
    fn save(&self, path: &Path) -> Result<()>;
    fn import_obj_with_notes(&mut self, path: &Path) -> Result<(u64, Vec<String>)>;
    fn import_stl_with_notes(
        &mut self,
        path: &Path,
        metres_per_unit: f32,
    ) -> Result<(u64, Vec<String>)>;
    fn export_obj(&self, path: &Path) -> Result<()>;
    fn import_gltf(&mut self, path: &Path) -> Result<GltfImport>;
    fn export_gltf(&self, path: &Path, options: &GltfExportOptions) -> Result<GltfExport>;
    fn export_stl(
        &self,
        path: &Path,
        metres_per_unit: f32,
        selection: Option<&BTreeSet<u64>>,
    ) -> Result<()>;
}

fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Imported")
}

impl SceneFiles for Scene {
    fn load_with_notes(path: &Path) -> Result<(Self, Vec<String>)> {
        Scene::from_bytes_with_notes(&read_file(path)?)
    }

    fn save(&self, path: &Path) -> Result<()> {
        write_file(path, &self.to_bytes()?)?;
        Ok(())
    }

    fn import_obj_with_notes(&mut self, path: &Path) -> Result<(u64, Vec<String>)> {
        self.import_obj_bytes_with_notes(file_name(path), &read_file(path)?)
    }

    fn import_stl_with_notes(
        &mut self,
        path: &Path,
        metres_per_unit: f32,
    ) -> Result<(u64, Vec<String>)> {
        self.import_stl_bytes_with_notes(file_name(path), &read_file(path)?, metres_per_unit)
    }

    fn export_obj(&self, path: &Path) -> Result<()> {
        write_file(path, &self.export_obj_bytes()?)?;
        Ok(())
    }

    /// A picked `.gltf` file's external buffers and images were not picked
    /// with it, so only `.glb` and embedded data import whole here.
    fn import_gltf(&mut self, path: &Path) -> Result<GltfImport> {
        self.import_gltf_bytes(file_name(path), &read_file(path)?)
    }

    fn export_gltf(&self, path: &Path, options: &GltfExportOptions) -> Result<GltfExport> {
        let export = self.export_gltf_bytes(options)?;
        write_file(path, &export.bytes)?;
        Ok(export)
    }

    fn export_stl(
        &self,
        path: &Path,
        metres_per_unit: f32,
        selection: Option<&BTreeSet<u64>>,
    ) -> Result<()> {
        write_file(path, &self.export_stl_bytes(metres_per_unit, selection)?)?;
        Ok(())
    }
}

/// Compile a scene's custom shaders on WebGPU. The browser cannot block, so
/// this runs as a task on the page's event loop.
pub(crate) fn validate_custom_shaders(
    cx: &mut App,
    backend: Backend,
    scene: Scene,
) -> Task<Result<()>> {
    cx.foreground_executor()
        .spawn(async move { backend.validate_custom_shaders_async(&scene).await })
}

fn local_storage() -> std::io::Result<web_sys::Storage> {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .ok_or_else(|| std::io::Error::other("this browser has no localStorage"))
}

/// A preference saved in `localStorage` under `key`.
pub(crate) fn load_preference(key: &Path) -> std::io::Result<Option<String>> {
    local_storage()?
        .get_item(&key.to_string_lossy())
        .map_err(|error| std::io::Error::other(js_message(&error)))
}

pub(crate) fn save_preference(key: &Path, value: &str) -> std::io::Result<()> {
    local_storage()?
        .set_item(&key.to_string_lossy(), value)
        .map_err(|error| std::io::Error::other(js_message(&error)))
}

/// The session IndexedDB holds.
pub(crate) struct StoredSession {
    pub name: String,
    /// The scene, as Save writes it.
    pub bytes: Vec<u8>,
    /// A document whose camera is newer than the scene's.
    pub view: Option<Vec<u8>>,
    /// It has changes that no file has.
    pub unsaved: bool,
}

async fn settled(promise: Promise) -> Result<JsValue> {
    JsFuture::from(promise)
        .await
        .map_err(|error| anyhow::anyhow!(js_message(&error)))
}

/// The autosaved session, if there is one.
pub(crate) async fn autosave_load() -> Result<Option<StoredSession>> {
    stored_session(settled(ss_session_load()).await?)
}

/// Unsaved work of a closed tab that another tab's autosave has replaced, if
/// there is any. A copy stays in storage, but it is returned only once.
pub(crate) async fn autosave_take_replaced() -> Result<Option<StoredSession>> {
    stored_session(settled(ss_session_take_replaced()).await?)
}

fn stored_session(value: JsValue) -> Result<Option<StoredSession>> {
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    let field = |name: &str| {
        Reflect::get(&value, &name.into())
            .ok()
            .filter(|field| !field.is_null() && !field.is_undefined())
    };
    let bytes = |field: JsValue| Uint8Array::new(&field).to_vec();
    Ok(Some(StoredSession {
        name: field("name")
            .and_then(|name| name.as_string())
            .unwrap_or_else(|| "Untitled".into()),
        bytes: bytes(field("bytes").context("the autosave has no scene")?),
        view: field("view").map(bytes),
        unsaved: field("unsaved").and_then(|unsaved| unsaved.as_bool()) != Some(false),
    }))
}

/// Replace the autosave, keeping unsaved work of another tab apart. Resolves
/// when IndexedDB has committed it.
pub(crate) async fn autosave_store(name: &str, bytes: &[u8], unsaved: bool) -> Result<()> {
    settled(ss_session_store(bytes, name, unsaved))
        .await
        .map(|_| ())
}

/// Store a new view, name and unsaved mark for the autosaved scene. `false`
/// means that another tab has replaced it, and nothing was written.
pub(crate) async fn autosave_store_view(name: &str, view: &[u8], unsaved: bool) -> Result<bool> {
    let written = settled(ss_session_store_view(view, name, unsaved)).await?;
    Ok(written.as_bool() == Some(true))
}

/// Copy the autosave where later saves do not reach it.
pub(crate) async fn autosave_set_aside() -> Result<()> {
    settled(ss_session_set_aside()).await.map(|_| ())
}
