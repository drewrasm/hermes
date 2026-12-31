// The commands in `src-tauri/src/main.rs`, and the archive that is open.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import type { ArchiveState } from "@/bindings/ArchiveState";
import type { Conversation } from "@/bindings/Conversation";
import type { Section } from "@/bindings/Section";

export const chooseArchive = () => invoke<void>("choose_archive");

export const openAgain = () => invoke<void>("open_again");

export const conversations = (section: Section) =>
  invoke<Conversation[]>("conversations", { section });

/** `undefined` until we know. */
export function useArchive(): ArchiveState | undefined {
  const [state, setState] = useState<ArchiveState>();
  useEffect(() => {
    let stopped = false;
    const update = (state: ArchiveState) => {
      if (!stopped) setState(state);
    };
    const listening = listen<ArchiveState>("archive-changed", (event) => update(event.payload));
    // Only ask once we listen, so no change is missed.
    listening.then(() => invoke<ArchiveState>("archive_state")).then(update);
    return () => {
      stopped = true;
      listening.then((stop) => stop());
    };
  }, []);
  return state;
}
