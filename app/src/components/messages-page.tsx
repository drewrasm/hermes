import { useEffect, useState } from "react";
import { conversations } from "@/archive";

/** Only counts them for now. The list is #63. */
export function MessagesPage() {
  const [count, setCount] = useState<number>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    conversations("main").then((found) => setCount(found.length), (error) => setError(String(error)));
  }, []);
  return (
    <div className="flex flex-col gap-2 px-6 py-5">
      <h1 className="font-heading text-[22px] font-bold">Messages</h1>
      {count !== undefined && (
        <p className="text-sm text-muted-foreground">
          {count.toLocaleString()} {count === 1 ? "conversation" : "conversations"}
        </p>
      )}
      {error && <p role="alert" className="text-sm text-destructive">Can’t read the archive: {error}</p>}
    </div>
  );
}
