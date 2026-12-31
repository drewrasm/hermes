import { useArchive } from "@/archive";
import { AppSidebar } from "@/components/app-sidebar";
import { NoArchive } from "@/components/no-archive";
import { MessagesPage } from "@/components/messages-page";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useRemembered } from "@/hooks/use-remembered";

const WIDTHS = { "--sidebar-width": "220px", "--sidebar-width-icon": "68px" } as React.CSSProperties;

export function App() {
  const shown = useArchive();
  const [sidebarOpen, setSidebarOpen] = useRemembered("sidebar-open", true);
  if (!shown) return null;
  const { revision, state } = shown;
  if (state.type !== "open") return <NoArchive state={state} revision={revision} />;
  return (
    <TooltipProvider>
      <SidebarProvider open={sidebarOpen} onOpenChange={setSidebarOpen} style={WIDTHS}>
        <AppSidebar />
        <SidebarInset>
          {/* Starts afresh each time an archive is opened, even the same one. */}
          <MessagesPage key={revision} />
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  );
}
