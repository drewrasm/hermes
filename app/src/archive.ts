// The commands in `src-tauri/src/main.rs`, and the archive that is open.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import type { Conversation } from "@/bindings/Conversation";
import type { Section } from "@/bindings/Section";
import type { Shown } from "@/bindings/Shown";

export const chooseArchive = () => invoke<void>("choose_archive");

export const openAgain = () => invoke<void>("open_again");

export const conversations = (section: Section) =>
  invoke<Conversation[]>("conversations", { section });

/** `undefined` until we know. */
export function useArchive(): Shown | undefined {
  const [shown, setShown] = useState<Shown>();
  useEffect(() => {
    let stopped = false;
    // The answer to our question can arrive after a newer event.
    const update = (next: Shown) => {
      if (!stopped) setShown((shown) => (shown && shown.revision > next.revision ? shown : next));
    };
    const listening = listen<Shown>("archive-changed", (event) => update(event.payload));
    // Only ask once we listen, so no change is missed.
    listening
      .then(() => invoke<Shown>("archive_state"))
      .then(update)
      .catch((error) => {
        const problem = { type: "other", value: String(error) } as const;
        update({ revision: 0, state: { type: "problem", folder: "", problem } });
      });
    return () => {
      stopped = true;
      listening.then((stop) => stop(), () => {});
    };
  }, []);
  return shown;
}
