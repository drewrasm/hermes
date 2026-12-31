import { MessageCircleIcon, PanelLeftIcon } from "lucide-react";
import { Logo } from "@/components/logo";
import { Button } from "@/components/ui/button";
import {
  Sidebar,
  SidebarContent,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@/components/ui/sidebar";

/** The canvas has more items. Each comes with its screen. */
export function AppSidebar() {
  const { open, toggleSidebar } = useSidebar();
  const label = open ? "Hide sidebar" : "Show sidebar";
  return (
    <Sidebar collapsible="icon" className="border-none">
      <SidebarHeader className="flex-row items-center gap-2.5 px-[22px] pt-6 pb-3 group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:px-0">
        {open && (
          <>
            <Logo />
            <span className="text-base font-bold text-foreground">Hermes</span>
          </>
        )}
        <Button
          variant="ghost"
          size="icon"
          className="ml-auto rounded-full group-data-[collapsible=icon]:mx-auto"
          onClick={toggleSidebar}
          aria-label={label}
          aria-expanded={open}
          title={`${label} (⌃⌘S)`}
        >
          <PanelLeftIcon className="size-[18px]" />
        </Button>
      </SidebarHeader>
      <SidebarContent>
        <nav aria-label="Main" className="px-3.5 group-data-[collapsible=icon]:px-3">
          <SidebarMenu>
            <SidebarMenuItem>
              <SidebarMenuButton
                isActive
                aria-current="page"
                tooltip="Messages"
                className="h-10 gap-2.5 rounded-[18px] px-3 group-data-[collapsible=icon]:size-11! group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:rounded-[14px] data-active:font-semibold [&_svg]:size-[18px]"
              >
                <MessageCircleIcon />
                <span className="group-data-[collapsible=icon]:sr-only">Messages</span>
              </SidebarMenuButton>
            </SidebarMenuItem>
          </SidebarMenu>
        </nav>
      </SidebarContent>
    </Sidebar>
  );
}
