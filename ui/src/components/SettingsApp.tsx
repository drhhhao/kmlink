import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { AppSnapshot, InitialMeta, PageId, PlatformKind, UiCmd } from "../types/kmlink";
import {
  getInitialMeta,
  getSnapshot,
  onSettingsShown,
  onSnapshot,
  onThemeChanged,
  sendCommand,
  syncWindowTheme,
  windowReady,
} from "../lib/api";
import { parsePageStrict, resolveInitialPage } from "../lib/page";
import { getPauseSummary } from "../lib/geom";
import { Sidebar } from "./Sidebar";
import { Topbar } from "./Topbar";
import { SpacePage } from "./SpacePage";
import { SharePage } from "./SharePage";
import { ConnPage } from "./ConnPage";
import { GeneralPage } from "./GeneralPage";
import { LogsPage } from "./LogsPage";

export const SettingsApp: React.FC = () => {
  const urlPageRef = useRef<string | null>(new URLSearchParams(window.location.search).get("page"));
  const [page, setPage] = useState<PageId>(() => parsePageStrict(urlPageRef.current) ?? "space");
  const [snap, setSnap] = useState<AppSnapshot | null>(null);
  const [platform, setPlatform] = useState<PlatformKind>("windows");
  const [metaReady, setMetaReady] = useState(false);
  const [shownSeq, setShownSeq] = useState(0);
  const initialPageResolvedRef = useRef(false);
  const latestSnapRef = useRef<AppSnapshot | null>(null);
  const themeLockedRef = useRef(true);
  const readySentRef = useRef(false);

  useEffect(() => {
    let alive = true;
    const applyDark = (dark: boolean) => {
      const root = document.documentElement;
      root.classList.add("no-trans");
      root.classList.toggle("dark", dark);
      void root.offsetHeight;
      root.classList.remove("no-trans");
      void syncWindowTheme(dark);
    };

    const metaP = getInitialMeta().catch(
      (): InitialMeta => ({
        dark: window.matchMedia("(prefers-color-scheme: dark)").matches,
        theme_locked: false,
        initial_page: null,
        daemon_mode: false,
        platform: "windows",
      })
    );
    const snapP = getSnapshot().catch(() => null);

    void Promise.all([metaP, snapP]).then(([meta, s]) => {
      if (!alive) return;
      const plat: PlatformKind = meta.platform ?? s?.platform ?? "windows";
      setPlatform(plat);
      document.documentElement.classList.toggle("os-macos", plat === "macos");
      themeLockedRef.current = meta.theme_locked;
      applyDark(meta.dark);
      const initialSnap = latestSnapRef.current ?? s;
      if (initialSnap) {
        if (!initialPageResolvedRef.current) {
          initialPageResolvedRef.current = true;
          setPage(resolveInitialPage(urlPageRef.current, meta.initial_page, initialSnap));
        }
        latestSnapRef.current = initialSnap;
        setSnap((prev) => prev ?? initialSnap);
      } else if (!initialPageResolvedRef.current) {
        initialPageResolvedRef.current = true;
        const explicit = parsePageStrict(urlPageRef.current) ?? parsePageStrict(meta.initial_page);
        if (explicit) setPage(explicit);
      }
      setMetaReady(true);
    });

    const mql = window.matchMedia("(prefers-color-scheme: dark)");
    const onMql = (e: MediaQueryListEvent) => {
      if (!themeLockedRef.current) applyDark(e.matches);
    };
    mql.addEventListener("change", onMql);

    let unSnap: (() => void) | undefined;
    let unTheme: (() => void) | undefined;
    let unShown: (() => void) | undefined;
    void onSnapshot((s) => {
      if (!alive) return;
      latestSnapRef.current = s;
      setSnap(s);
    }).then((u) => {
      if (!alive) u();
      else unSnap = u;
    });
    void onThemeChanged((dark) => {
      if (alive) applyDark(dark);
    }).then((u) => {
      if (!alive) u();
      else unTheme = u;
    });
    void onSettingsShown(() => {
      if (!alive) return;
      setShownSeq((n) => n + 1);
      void getSnapshot().then((s) => {
        if (!alive) return;
        latestSnapRef.current = s;
        setSnap(s);
      });
    }).then((u) => {
      if (!alive) u();
      else unShown = u;
    });

    return () => {
      alive = false;
      mql.removeEventListener("change", onMql);
      unSnap?.();
      unTheme?.();
      unShown?.();
    };
  }, []);

  const hasSnap = snap !== null;
  useLayoutEffect(() => {
    if (!hasSnap || !metaReady || readySentRef.current) return;
    void document.body.offsetHeight;
    const timer = window.setTimeout(() => {
      if (readySentRef.current) return;
      readySentRef.current = true;
      void windowReady("settings");
    }, 0);
    return () => window.clearTimeout(timer);
  }, [hasSnap, metaReady]);

  const handleCmd = useCallback(async (cmd: UiCmd) => {
    const reply = await sendCommand(cmd);
    if (reply.snapshot) setSnap(reply.snapshot);
    return { ok: reply.ok, error: reply.error };
  }, []);

  if (!snap || !metaReady) {
    return null;
  }

  const handleToggleGlobalPause = async () => {
    const summary = getPauseSummary(snap);
    if (summary.effectivePaused) {
      if (snap.paused) {
        await handleCmd({ cmd: "set_pause", paused: false });
      }
      if (!snap.paused || !summary.isMulti) {
        for (const p of summary.connPeers) {
          if (p.paused) {
            await handleCmd({ cmd: "set_peer_pause", id: p.id, paused: false });
          }
        }
      }
    } else {
      await handleCmd({ cmd: "set_pause", paused: true });
    }
  };

  return (
    <div className="app-window">
      <Sidebar page={page} onSelect={setPage} snap={snap} platform={platform} />
      <main className="main-area">
        <Topbar
          page={page}
          snap={snap}
          platform={platform}
          onTogglePause={() => void handleToggleGlobalPause()}
          onRequestAccessibility={() => void handleCmd({ cmd: "request_accessibility" })}
        />
        <div className="content">
          {page === "space" && <SpacePage key="space" snap={snap} resetSeq={shownSeq} onCmd={handleCmd} />}
          {page === "share" && <SharePage key="share" snap={snap} onCmd={handleCmd} />}
          {page === "conn" && <ConnPage key="conn" snap={snap} resetSeq={shownSeq} onCmd={handleCmd} />}
          {page === "general" && <GeneralPage key="general" snap={snap} resetSeq={shownSeq} onCmd={handleCmd} />}
          {page === "logs" && snap.supports_logs_tab && <LogsPage key="logs" snap={snap} />}
        </div>
      </main>
    </div>
  );
};
