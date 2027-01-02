// What stands between a pack and the game: how an import went, and files that only a person can download.

import { CircleCheck, ExternalLink, FolderOpen, KeyRound, Play, TriangleAlert } from "lucide-react";
import { LOADER_LABEL, type ManualFile } from "../api";
import { enterKey, launch, openFolder, openUrl, plural, usePack, useStore } from "../store";
import { Button, Modal } from "./ui";

function ManualFiles({ files }: { files: ManualFile[] }) {
  return (
    <>
      <p className="muted">
        {files.length === 1 ? "Its author only allows" : "Their authors only allow"} downloads from the project page. Save {files.length === 1 ? "the file" : "the files"} in
        your Downloads folder, and mcpack finds {files.length === 1 ? "it" : "them"} there by itself.
      </p>
      <ul className="manual-files">
        {files.map((f) => (
          <li key={f.filename}>
            <div className="grow">
              <div className="truncate" style={{ fontWeight: 500 }}>
                {f.name}
              </div>
              <div className="mono faint truncate selectable">{f.filename}</div>
            </div>
            {f.page_url && (
              <Button size="sm" onClick={() => openUrl(f.page_url!)}>
                <ExternalLink size={13} />
                Open page
              </Button>
            )}
          </li>
        ))}
      </ul>
    </>
  );
}

/** A launch stopped because files are missing that the launcher may not download. */
export function MissingFilesDialog() {
  const isOpen = useStore((s) => s.dialog === "missing-files");
  const missing = useStore((s) => s.missing);
  const pack = usePack();
  const close = () => useStore.getState().dialog === "missing-files" && useStore.getState().open(null);
  if (!missing || pack?.id !== missing.packId) return null;
  const go = (without: boolean) => {
    close();
    void launch(pack, { allowMissing: without });
  };
  const n = missing.files.length;
  return (
    <Modal open={isOpen} onClose={close} label="Files to download" title={`${plural(n, "file")} to download by hand`} style={{ width: 520 }}>
      <div className="modal-body scroll">
        <ManualFiles files={missing.files} />
      </div>
      <div className="modal-foot">
        <Button variant="ghost" title="Files can also be put in this folder of the pack" onClick={() => openFolder(pack, "manual")}>
          <FolderOpen size={13} />
          Pack's folder for them
        </Button>
        <span className="grow" />
        <Button onClick={() => go(true)} title="The game may miss content, or not start at all">
          Start without
        </Button>
        <Button variant="primary" onClick={() => go(false)}>
          <Play size={13} fill="currentColor" />
          Launch again
        </Button>
      </div>
    </Modal>
  );
}

/** How an import went, when there is more to say than that it worked. */
export function ImportedDialog() {
  const isOpen = useStore((s) => s.dialog === "imported");
  const r = useStore((s) => s.imported);
  const needsKey = useStore((s) => !s.config?.curseforge_api_key) && !!r?.todo.some((t) => /api key/i.test(t));
  const close = () => useStore.getState().dialog === "imported" && useStore.getState().open(null);
  if (!r) return null;
  // The files have their own list; what is left of the steps is said in words.
  const steps = r.todo.filter((t) => !r.manual.length || !r.manual.some((f) => t.includes(f.filename)));
  return (
    <Modal open={isOpen} onClose={close} label="Import result" title={`Imported ${r.pack.name}`} style={{ width: 540 }}>
      <div className="modal-body scroll">
        <p className="muted">
          Minecraft {r.pack.minecraft} · {LOADER_LABEL[r.pack.loader]} {r.pack.loaderVersion} · {plural(r.mods, "mod")}
        </p>
        {r.ready && (
          <p className="row">
            <CircleCheck size={15} className="tone-ok" /> Everything is there.
          </p>
        )}
        {steps.length > 0 && (
          <div>
            <h3>Before you can play</h3>
            <ul className="bullets">
              {steps.map((t) => (
                <li key={t}>{t}</li>
              ))}
            </ul>
          </div>
        )}
        {r.manual.length > 0 && (
          <div>
            <h3>{plural(r.manual.length, "file")} to download by hand</h3>
            <ManualFiles files={r.manual} />
          </div>
        )}
        {r.warnings.filter((w) => !r.todo.includes(w)).length > 0 && (
          <details open={r.warnings.length < 4}>
            <summary>Good to know ({r.warnings.length})</summary>
            <ul className="bullets">
              {r.warnings.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          </details>
        )}
      </div>
      <div className="modal-foot">
        <Button variant="ghost" onClick={close}>
          Close
        </Button>
        {needsKey ? (
          <Button variant="primary" onClick={enterKey}>
            <KeyRound size={13} />
            Enter a key
          </Button>
        ) : (
          <Button
            variant="primary"
            onClick={() => {
              close();
              void launch(r.pack);
            }}
          >
            <Play size={13} fill="currentColor" />
            Launch
          </Button>
        )}
      </div>
    </Modal>
  );
}

/** The game would change worlds for good: the player is asked once about each. */
export function WorldsAtRiskDialog() {
  const isOpen = useStore((s) => s.dialog === "worlds-at-risk");
  const risk = useStore((s) => s.atRisk);
  const pack = usePack();
  const close = () => useStore.getState().dialog === "worlds-at-risk" && useStore.getState().open(null);
  if (!risk || pack?.id !== risk.packId) return null;
  const to = (tab: "worlds" | "history") => {
    close();
    useStore.getState().setTab(tab);
  };
  const n = risk.worlds.length;
  const open = risk.worlds.filter((w) => !w.kept);
  return (
    <Modal open={isOpen} onClose={close} label="Worlds at risk" title={n === 1 ? "A world would change for good" : `${n} worlds would change for good`} style={{ width: 540 }}>
      <div className="modal-body scroll">
        <ul className="risks selectable">
          {risk.worlds.map((w) => (
            <li key={w.id}>
              <TriangleAlert size={15} className="tone-warn" />
              <span>
                “{w.name}” {w.risk}.
              </span>
            </li>
          ))}
        </ul>
        <p className="muted">
          {open.length === 0
            ? `That only happens when you open ${n === 1 ? "it" : "them"}. mcpack keeps ${n === 1 ? "it" : "them"} in the history as ${n === 1 ? "it is" : "they are"} now, so you can go back.`
            : `That only happens when you open ${n === 1 ? "it" : "them"}. ${open.map((w) => w.name).join(", ")} ${open.length === 1 ? "is" : "are"} too big to be kept by itself: make a copy first, under Worlds.`}
        </p>
      </div>
      <div className="modal-foot">
        <Button variant="ghost" title="Go back to the mods it was played with" onClick={() => to("history")}>
          History
        </Button>
        <Button variant="ghost" title="Look what exactly would vanish" onClick={() => to("worlds")}>
          Look at the {n === 1 ? "world" : "worlds"}
        </Button>
        <span className="grow" />
        <Button onClick={close}>Cancel</Button>
        <Button
          variant="primary"
          onClick={() => {
            close();
            void launch(pack, { ...risk.opts, askWorlds: false });
          }}
        >
          <Play size={13} fill="currentColor" />
          Launch anyway
        </Button>
      </div>
    </Modal>
  );
}
