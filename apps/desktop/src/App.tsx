import { ChatPage } from "@/pages/ChatPage";
import { HomePage } from "@/pages/HomePage";
import { NotesPage } from "@/pages/NotesPage";
import { PrivacyPage } from "@/pages/PrivacyPage";
import { ProjectsPage } from "@/pages/ProjectsPage";
import { SettingsPage } from "@/pages/SettingsPage";
import { SummariesPage } from "@/pages/SummariesPage";
import { TimelinePage } from "@/pages/TimelinePage";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger,
} from "@/components/kino/sidebar";
import { ThemeToggle } from "@/components/kino/theme-switcher";
import {
  ChartNoAxesGanttIcon,
  FileTextIcon,
  FolderIcon,
  LayoutDashboardIcon,
  MessageSquareIcon,
  NotebookPenIcon,
  SettingsIcon,
  ShieldCheckIcon,
  type LucideIcon,
} from "lucide-react";
import { useState } from "react";

interface PageDefinition {
  id: string;
  label: string;
  icon: LucideIcon;
}

const PAGES: PageDefinition[] = [
  { id: "dashboard", label: "Dashboard", icon: LayoutDashboardIcon },
  { id: "timeline", label: "Timeline", icon: ChartNoAxesGanttIcon },
  { id: "projects", label: "Projects", icon: FolderIcon },
  { id: "summaries", label: "Summaries", icon: FileTextIcon },
  { id: "chat", label: "Chat", icon: MessageSquareIcon },
  { id: "notes", label: "Notes", icon: NotebookPenIcon },
  { id: "settings", label: "Settings", icon: SettingsIcon },
  { id: "privacy", label: "Privacy / Data", icon: ShieldCheckIcon },
];

function ActivePage({ id }: { id: string }) {
  switch (id) {
    case "dashboard":
      return <HomePage />;
    case "timeline":
      return <TimelinePage />;
    case "projects":
      return <ProjectsPage />;
    case "summaries":
      return <SummariesPage />;
    case "chat":
      return <ChatPage />;
    case "notes":
      return <NotesPage />;
    case "settings":
      return <SettingsPage />;
    case "privacy":
      return <PrivacyPage />;
    default:
      return <HomePage />;
  }
}

function App() {
  const [activeId, setActiveId] = useState("dashboard");
  const active = PAGES.find((page) => page.id === activeId) ?? PAGES[0];

  return (
    <SidebarProvider className="bg-background text-foreground" shortcut="mod+b">
      <Sidebar collapsible="icon" aria-label="HyprRecal navigation">
        <SidebarHeader>
          <div className="flex items-center gap-2">
            <LayoutDashboardIcon />
            <span className="truncate font-medium">HyprRecal</span>
          </div>
        </SidebarHeader>
        <SidebarContent>
          <SidebarGroup>
            <SidebarGroupLabel>Workspace</SidebarGroupLabel>
            <SidebarMenu>
              {PAGES.map((page) => (
                <SidebarMenuItem key={page.id}>
                  <SidebarMenuButton
                    isActive={page.id === active.id}
                    tooltip={page.label}
                    render={
                      <button type="button" onClick={() => setActiveId(page.id)} />
                    }
                  >
                    <page.icon />
                    <span>{page.label}</span>
                  </SidebarMenuButton>
                </SidebarMenuItem>
              ))}
            </SidebarMenu>
          </SidebarGroup>
        </SidebarContent>
        <SidebarFooter className="text-muted-foreground text-xs">
          <div className="flex w-full items-center gap-1">
            <span className="min-w-0 flex-1 truncate">Local-first · Hyprland</span>
            <ThemeToggle icon="eclipse" size="icon-sm" variant="ghost" />
          </div>
        </SidebarFooter>
      </Sidebar>
      <SidebarInset className="p-(--surface-padding-lg)">
        <header className="flex min-w-0 items-center gap-2 pb-(--surface-gap)">
          <SidebarTrigger aria-label="Toggle navigation" />
          <span className="text-muted-foreground min-w-0 truncate text-xs">
            {active.label}
          </span>
        </header>
        <ActivePage id={active.id} />
      </SidebarInset>
    </SidebarProvider>
  );
}

export default App;
