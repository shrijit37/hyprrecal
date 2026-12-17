import { createContext, lazy, Suspense, useContext, useState } from "react";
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
import { DaemonHealthCard } from "@/components/home/daemon-health-card";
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

import { Skeleton, SkeletonText } from "@/components/kino/skeleton";

const ChatPage = lazy(() => import("@/pages/ChatPage").then((module) => ({ default: module.ChatPage })));
const HomePage = lazy(() => import("@/pages/HomePage").then((module) => ({ default: module.HomePage })));
const NotesPage = lazy(() => import("@/pages/NotesPage").then((module) => ({ default: module.NotesPage })));
const PrivacyPage = lazy(() => import("@/pages/PrivacyPage").then((module) => ({ default: module.PrivacyPage })));
const ProjectsPage = lazy(() => import("@/pages/ProjectsPage").then((module) => ({ default: module.ProjectsPage })));
const SettingsPage = lazy(() => import("@/pages/SettingsPage").then((module) => ({ default: module.SettingsPage })));
const SummariesPage = lazy(() => import("@/pages/SummariesPage").then((module) => ({ default: module.SummariesPage })));
const TimelinePage = lazy(() => import("@/pages/TimelinePage").then((module) => ({ default: module.TimelinePage })));

interface PageDefinition {
  id: string;
  label: string;
  icon: LucideIcon;
  component: React.LazyExoticComponent<() => React.JSX.Element>;
}

const ActivePageContext = createContext(true);

const PAGES: PageDefinition[] = [
  { id: "dashboard", label: "Dashboard", icon: LayoutDashboardIcon, component: HomePage },
  { id: "timeline", label: "Timeline", icon: ChartNoAxesGanttIcon, component: TimelinePage },
  { id: "projects", label: "Projects", icon: FolderIcon, component: ProjectsPage },
  { id: "summaries", label: "Summaries", icon: FileTextIcon, component: SummariesPage },
  { id: "chat", label: "Chat", icon: MessageSquareIcon, component: ChatPage },
  { id: "notes", label: "Notes", icon: NotebookPenIcon, component: NotesPage },
  { id: "settings", label: "Settings", icon: SettingsIcon, component: SettingsPage },
  { id: "privacy", label: "Privacy / Data", icon: ShieldCheckIcon, component: PrivacyPage },
];

function PageFallback() {
  return (
    <section className="flex w-full flex-col gap-3 p-1" aria-label="Loading page">
      <Skeleton className="h-8 w-48" />
      <SkeletonText className="w-2/3" />
      <Skeleton className="h-48 w-full" />
    </section>
  );
}

/** Mounted pages are hidden, not destroyed: navigation preserves UI state. */
function PageHost({
  activeId,
  visited,
}: {
  activeId: string;
  visited: Set<string>;
}) {
  return (
    <>
      {PAGES.filter(({ id }) => visited.has(id)).map(({ id, component: Component }) => (
        <div
          key={id}
          hidden={id !== activeId}
          className="w-full"
          aria-hidden={id !== activeId}
          inert={id !== activeId}
        >
          <ActivePageContext.Provider value={id === activeId}>
            <Suspense fallback={id === activeId ? <PageFallback /> : null}>
              <Component />
            </Suspense>
          </ActivePageContext.Provider>
        </div>
      ))}
    </>
  );
}

function App() {
  const [activeId, setActiveId] = useState("dashboard");
  const [visited, setVisited] = useState(() => new Set(["dashboard"]));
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
                    onClick={() => {
                      setActiveId(page.id);
                      setVisited((current) => new Set(current).add(page.id));
                    }}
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
          <div className="flex w-full flex-col gap-2">
            <div className="flex w-full items-center gap-1">
              <span className="min-w-0 flex-1 truncate">Local-first · Hyprland</span>
              <ThemeToggle icon="eclipse" size="icon-sm" variant="ghost" />
            </div>
            <DaemonHealthCard />
          </div>
        </SidebarFooter>
      </Sidebar>

      <SidebarInset className="min-w-0 overflow-auto">
        <header className="flex h-12 shrink-0 items-center gap-2 border-b px-4 lg:hidden">
          <SidebarTrigger />
          <span className="truncate text-sm font-medium">{active.label}</span>
        </header>
        <div className="min-w-0 p-(--surface-padding)">
          <PageHost activeId={activeId} visited={visited} />
        </div>
      </SidebarInset>
    </SidebarProvider>
  );
}

export function useIsActivePage(): boolean {
  return useContext(ActivePageContext);
}

export default App;
