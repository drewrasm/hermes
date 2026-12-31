import { FolderIcon, InfoIcon } from "lucide-react";
import { type ReactNode, useState } from "react";
import { chooseArchive, openAgain } from "@/archive";
import type { ArchiveState } from "@/bindings/ArchiveState";
import type { Problem } from "@/bindings/Problem";
import { Logo } from "@/components/logo";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { cn } from "@/lib/utils";

type Words = {
  label: string;
  title: string;
  text: ReactNode;
  /** Trying again won't help until they choose another folder. */
  chooseFirst?: boolean;
};

/** Shown when no archive is open: the first time, or when the last one can't be opened. */
export function NoArchive({ state, revision }: { state: Exclude<ArchiveState, { type: "open" }>; revision: number }) {
  if (state.type === "opening") {
    return (
      <Screen
        // Most open at once, so don't flash this.
        className="animate-in fade-in fill-mode-both delay-500"
        words={{ label: "One moment", title: "Opening your archive…", text: "A drive that was asleep can take a little while." }}
        note={<Folder folder={state.folder} />}
        buttons={<BigButton variant="outline" onClick={chooseArchive}>Open another archive…</BigButton>}
      />
    );
  }
  if (state.type === "none") {
    return (
      <Screen
        words={{
          label: "Welcome",
          title: "Every message you’ve saved, ready to read.",
          text: "Open the folder that holds your Hermes archive. Hermes only reads it here: it never changes what’s saved, and nothing leaves this Mac.",
        }}
        note={
          <>
            <InfoIcon />
            <AlertDescription>
              No archive yet? For now, you make one in Terminal with <Code>hermes ingest</Code>.
            </AlertDescription>
          </>
        }
        buttons={<BigButton onClick={chooseArchive}>Open archive…</BigButton>}
      />
    );
  }
  const words = explain(state.problem);
  return (
    <Screen
      words={words}
      alert={revision}
      note={state.folder && <Folder folder={state.folder} before={state.problem.type === "missing" && "Last opened from "} />}
      buttons={
        words.chooseFirst ? (
          <>
            <TryAgain variant="outline" />
            <BigButton onClick={chooseArchive}>Open archive…</BigButton>
          </>
        ) : (
          <>
            <BigButton variant="outline" onClick={chooseArchive}>Open another archive…</BigButton>
            <TryAgain />
          </>
        )
      }
    />
  );
}

function TryAgain({ variant }: { variant?: "outline" }) {
  const [trying, setTrying] = useState(false);
  return (
    <BigButton
      variant={variant}
      // Not `disabled`, which would lose the keyboard focus.
      aria-disabled={trying}
      onClick={() => {
        if (trying) return;
        setTrying(true);
        openAgain().finally(() => setTrying(false));
      }}
    >
      {trying ? "Trying…" : "Try again"}
    </BigButton>
  );
}

function Folder({ folder, before }: { folder: string; before?: ReactNode }) {
  return (
    <>
      <FolderIcon />
      <AlertDescription className="min-w-0 break-words">
        {before}
        <Code>{folder}</Code>
      </AlertDescription>
    </>
  );
}

function explain(problem: Problem): Words {
  switch (problem.type) {
    case "missing":
      return {
        label: "Archive not found",
        title: "We can’t find your archive.",
        text: "If it’s on an external drive, plug the drive in and try again. If you moved or renamed the folder, choose where it is now.",
        chooseFirst: true,
      };
    case "notAnArchive":
      return {
        label: "Not an archive",
        title: "This folder isn’t a Hermes archive.",
        text: "Something else is in the place where your archive was. Choose the folder that Hermes saved your messages in.",
        chooseFirst: true,
      };
    case "needsNewerHermes":
      return {
        label: "Update needed",
        title: "This archive needs a newer Hermes.",
        text: "A newer version of Hermes saved it. Update Hermes on this Mac, then try again. Your messages are safe, and nothing was changed.",
      };
    case "needsUpdate":
      return {
        label: "Update needed",
        title: "This archive needs an update first.",
        text: <>An older version of Hermes saved it. Run <Code>hermes ingest</Code> in Terminal to update it, then try again.</>,
      };
    case "busy":
      return {
        label: "Archive in use",
        title: "Hermes is busy with this archive.",
        text: "Wait until it has finished saving, then try again.",
      };
    case "denied":
      return {
        label: "No access",
        title: "Hermes isn’t allowed to open this folder.",
        text: "Check its access in System Settings › Privacy & Security › Files and Folders, then try again.",
      };
    case "other":
      return {
        label: "Something went wrong",
        title: "This archive can’t be opened.",
        text: problem.value,
      };
  }
}

type ScreenProps = {
  words: Words;
  /** Read the words out, again each time this changes. */
  alert?: number;
  note: ReactNode;
  buttons: ReactNode;
  className?: string;
};

function Screen({ words, alert, note, buttons, className }: ScreenProps) {
  return (
    <main className={cn("flex min-h-svh flex-col bg-background px-16 pt-8 pb-10", className)}>
      <div className="flex items-center gap-2.5">
        <Logo />
        <span className="text-[17px] font-bold">Hermes</span>
      </div>
      <div className="m-auto flex w-full max-w-[760px] flex-col gap-9 py-12">
        <div key={alert} className="flex flex-col gap-4" role={alert === undefined ? undefined : "alert"}>
          <p className="text-sm font-semibold tracking-[0.02em] text-primary uppercase">{words.label}</p>
          <h1 className="font-heading text-[44px] leading-[1.1] font-bold tracking-[-0.02em]">{words.title}</h1>
          <p className="text-lg leading-relaxed text-secondary-foreground">{words.text}</p>
        </div>
        {note && <Alert
          role="note"
          className="items-center rounded-[18px] border-none bg-muted px-4 py-3.5 text-secondary-foreground has-[>svg]:gap-x-3 *:[svg]:row-span-1 *:[svg]:size-5 *:[svg]:translate-y-0 *:data-[slot=alert-description]:text-secondary-foreground"
        >
          {note}
        </Alert>}
      </div>
      <Separator />
      <div className="flex flex-wrap items-center justify-end gap-3 pt-6">{buttons}</div>
    </main>
  );
}

function BigButton(props: React.ComponentProps<typeof Button>) {
  return <Button {...props} className="h-11 rounded-full px-6 text-[15px] font-semibold" />;
}

function Code({ children }: { children: ReactNode }) {
  return <code className="font-mono text-[0.92em] text-foreground">{children}</code>;
}
