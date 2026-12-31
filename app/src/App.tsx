import { useArchive } from "@/archive";
import { AppSidebar } from "@/components/app-sidebar";
import { NoArchive } from "@/components/no-archive";
import { MessagesPage } from "@/components/messages-page";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useRemembered } from "@/hooks/use-remembered";

const WIDTHS = { "--sidebar-width": "220px", "--sidebar-width-icon": "68px" } as React.CSSProperties;

export function App() {
  const archive = useArchive();
  const [sidebarOpen, setSidebarOpen] = useRemembered("sidebar-open", true);
  if (!archive) return null;
  if (archive.type !== "open") return <NoArchive state={archive} />;
  return (
    <TooltipProvider>
      <SidebarProvider open={sidebarOpen} onOpenChange={setSidebarOpen} style={WIDTHS}>
        <AppSidebar />
        <SidebarInset>
          {/* Another archive starts afresh. */}
          <MessagesPage key={archive.folder} />
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  );
}
