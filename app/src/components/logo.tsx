import { ArchiveIcon } from "lucide-react";
import { cn } from "@/lib/utils";

export function Logo({ className }: { className?: string }) {
  return (
    <div className={cn("flex size-[30px] shrink-0 items-center justify-center rounded-lg bg-primary text-primary-foreground", className)}>
      <ArchiveIcon className="size-4" aria-hidden />
    </div>
  );
}
