import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke, setupWindow } from './backend';
import type { DestinationCheck, FontCatalogResponse, FontOption, Mode, OperationStatus, Page, RouteMode, Scope, SetupInfo, SetupSubPage, StartupMode, Theme } from './backend';

export type FeedbackIntent = 'info' | 'success' | 'warning' | 'error';
export type AppSourceFilter = 'all' | 'start' | 'desktop';
export type FontLangFilter = 'all' | 'zh' | 'en';

const CHROME_EXIT_MS = 160;
const PROGRESS_SETTLE_MS = 270;
const COMPLETION_SETTLE_MS = 220;
const FEEDBACK_EXIT_MS = 200;

const pageOrder: Page[] = ['location', 'setup', 'confirm'];
const setupSubOrder: SetupSubPage[] = ['preferences', 'apps', 'fonts'];
const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);
const prefersReducedMotion = () => window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;

export function useInstaller() {
  const [info, setInfo] = useState<SetupInfo | null>(null);
  const [loadError, setLoadError] = useState('');
  const [mode, setMode] = useState<Mode>('install');
  const [page, setPage] = useState<Page>('location');
  const [subPage, setSubPage] = useState<SetupSubPage>('preferences');
  const [furthestPage, setFurthestPage] = useState(0);
  const [scope, setScope] = useState<Scope>('current-user');
  const [installPath, setInstallPath] = useState('');
  const [destination, setDestination] = useState<DestinationCheck>({ valid: false, message: '正在检查安装位置…', space: '' });
  const [checking, setChecking] = useState(true);
  const [theme, setTheme] = useState<Theme>('system');
  const [startupEnabled, setStartupEnabled] = useState(true);
  const [startupMode, setStartupMode] = useState<StartupMode>('task');
  const [desktopShortcut, setDesktopShortcut] = useState(false);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [query, setQuery] = useState('');
  const [appSourceFilter, setAppSourceFilter] = useState<AppSourceFilter>('all');
  const [appIcons, setAppIcons] = useState<Record<string, string>>({});
  const iconStatusRef = useRef<Map<string, 'idle' | 'loading' | 'loaded' | 'failed'>>(new Map());
  const [fonts, setFonts] = useState<FontOption[]>([]);
  const [fontCatalogTag, setFontCatalogTag] = useState('');
  const [fontCatalogSource, setFontCatalogSource] = useState('');
  const [fontsLoading, setFontsLoading] = useState(false);
  const [fontsError, setFontsError] = useState('');
  const [fontRouteMode, setFontRouteMode] = useState<RouteMode>('smart');
  const fontRequestRef = useRef(0);
  const [selectedFonts, setSelectedFonts] = useState<Set<string>>(new Set());
  const [fontQuery, setFontQuery] = useState('');
  const [fontLangFilter, setFontLangFilter] = useState<FontLangFilter>('all');
  const [uninstallOpen, setUninstallOpen] = useState(false);
  const [deletePersonalData, setDeletePersonalData] = useState(false);
  const [feedback, setFeedbackState] = useState<{ message: string; intent: FeedbackIntent }>({ message: '', intent: 'info' });
  const [feedbackExiting, setFeedbackExiting] = useState(false);
  const [feedbackPaused, setFeedbackPaused] = useState(false);
  const feedbackExitTimerRef = useRef<number | undefined>(undefined);
  const [pending, setPending] = useState(false);
  const [exitingChrome, setExitingChrome] = useState(false);
  const [browsing, setBrowsing] = useState(false);
  const browsingRef = useRef(false);
  const [token, setToken] = useState<string | null>(null);
  const [reportedProgress, setReportedProgress] = useState(0);
  const [completing, setCompleting] = useState(false);
  const [phase, setPhase] = useState<'idle' | 'running' | 'complete' | 'failed'>('idle');
  const [launchOnFinish, setLaunchOnFinish] = useState(true);
  const [launching, setLaunching] = useState(false);
  const busyRef = useRef(false);
  const launchingRef = useRef(false);
  const disposedRef = useRef(false);
  const transitionTimers = useRef<Set<number>>(new Set());
  const smoothCompleteRef = useRef(false);
  const finishWaitersRef = useRef<(() => void)[]>([]);
  const autoStarted = useRef(false);
  const scopeRequest = useRef(0);
  const lastProgress = useRef(0);
  const busy = pending || token !== null;
  const complete = phase === 'complete';
  const isAutoUpdate = mode === 'update' && !!info?.auto_update;
  const canInstall = !!info?.payload_ready && info.checks.every(check => check.passed) && (mode !== 'update' || !!info.update_eligibility?.allowed);

  function setFeedback(next: { message: string; intent: FeedbackIntent }) {
    if (feedbackExitTimerRef.current !== undefined) {
      window.clearTimeout(feedbackExitTimerRef.current);
      feedbackExitTimerRef.current = undefined;
    }
    setFeedbackExiting(false);
    setFeedbackPaused(false);
    setFeedbackState(prev => (prev.message === next.message && prev.intent === next.intent ? prev : next));
  }

  const notifySmoothComplete = useCallback(() => {
    smoothCompleteRef.current = true;
    finishWaitersRef.current.splice(0).forEach(resolve => resolve());
  }, []);

  useEffect(() => {
    return () => {
      if (feedbackExitTimerRef.current !== undefined) {
        window.clearTimeout(feedbackExitTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    disposedRef.current = false;
    return () => {
      disposedRef.current = true;
      transitionTimers.current.forEach(id => window.clearTimeout(id));
      transitionTimers.current.clear();
      finishWaitersRef.current.splice(0).forEach(resolve => resolve());
    };
  }, []);

  function waitMs(ms: number): Promise<boolean> {
    if (ms <= 0) return Promise.resolve(!disposedRef.current);
    return new Promise(resolve => {
      const id = window.setTimeout(() => {
        transitionTimers.current.delete(id);
        resolve(!disposedRef.current);
      }, ms);
      transitionTimers.current.add(id);
    });
  }

  useEffect(() => {
    let disposed = false;
    invoke<SetupInfo>('setup_info').then(result => {
      if (disposed) return;
      setInfo(result);
      setMode(result.mode);
      document.title = result.mode === 'uninstall' ? 'Glide-Dock 卸载程序' : 'Glide-Dock 安装程序';
      if (result.mode === 'uninstall') setChecking(false);
      setScope(result.existing?.scope ?? 'current-user');
      setInstallPath(result.install_directory);
      setPage(result.mode === 'update' ? 'confirm' : 'location');
      setUninstallOpen(result.mode === 'uninstall');
      const blockedUpdate = result.mode === 'update' && !result.update_eligibility?.allowed;
      setFeedback({
        message: blockedUpdate ? result.update_eligibility?.message ?? '无法读取版本信息。' : '',
        intent: blockedUpdate ? 'warning' : 'info',
      });
      if (result.mode === 'install') {
        void refreshFonts('smart');
      }
    }).catch(error => {
      if (disposed) return;
      setLoadError('无法读取安装信息：' + errorText(error));
      setFeedback({ message: '暂时无法继续，请重新检查安装信息。', intent: 'error' });
    });
    return () => { disposed = true; };
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    setupWindow.onCloseRequested(event => {
      if (busyRef.current) event.preventDefault();
    }).then(dispose => { if (disposed) dispose(); else unlisten = dispose; }).catch(console.error);
    return () => { disposed = true; unlisten?.(); };
  }, []);

  useEffect(() => {
    if (!info || !['install', 'update'].includes(mode) || busy || complete) return;
    if (mode === 'update' && !info.update_eligibility?.allowed) { setChecking(false); return; }
    let cancelled = false;
    setChecking(true);
    setDestination({ valid: false, message: '正在检查安装位置…', space: '' });
    const timer = window.setTimeout(async () => {
      try {
        const result = await invoke<DestinationCheck>('check_destination', { installDirectory: installPath.trim(), scope, update: mode === 'update' });
        if (!cancelled) setDestination(result);
      } catch (error) {
        if (!cancelled) setDestination({ valid: false, message: errorText(error), space: '' });
      } finally {
        if (!cancelled) setChecking(false);
      }
    }, 180);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [info, installPath, scope, mode, busy, complete]);

  useEffect(() => {
    if (!info?.auto_update || mode !== 'update' || phase !== 'idle' || busyRef.current
      || checking || !destination.valid || !canInstall || autoStarted.current) return;
    autoStarted.current = true;
    void beginInstall();
  }, [info, mode, phase, checking, destination.valid, canInstall]);

  useEffect(() => {
    if (!token) return;
    let cancelled = false;
    let timer: number | undefined;
    const waitForSmoothCompletion = () => {
      if (prefersReducedMotion() || smoothCompleteRef.current) {
        smoothCompleteRef.current = true;
        return Promise.resolve();
      }
      return new Promise<void>(resolve => {
        const fallbackId = window.setTimeout(() => {
          resolve();
        }, 2000);
        finishWaitersRef.current.push(() => {
          window.clearTimeout(fallbackId);
          resolve();
        });
      });
    };
    const poll = async () => {
      try {
        const status = await invoke<OperationStatus>('operation_status', { token });
        if (cancelled) return;
        const percent = status.phase === 'complete' ? 100 : Math.min(99, Math.max(lastProgress.current, status.percent));
        lastProgress.current = percent;
        setReportedProgress(percent);
        if (status.phase === 'complete') {
          setCompleting(true);
        }
        setFeedback({ message: status.message, intent: status.phase === 'failed' ? 'error' : status.warnings?.length ? 'warning' : status.phase === 'complete' ? 'success' : 'info' });
        if (status.phase === 'running') {
          timer = window.setTimeout(poll, 120);
          return;
        }
        await invoke('finish_operation', { token });
        if (cancelled) return;
        if (status.phase === 'complete') {
          await waitForSmoothCompletion();
          if (cancelled) return;
          if (!prefersReducedMotion()) {
            await new Promise<void>(resolve => {
              timer = window.setTimeout(resolve, COMPLETION_SETTLE_MS);
            });
            if (cancelled) return;
          }
        }
        busyRef.current = false;
        setToken(null);
        setPhase(status.phase);
        if (status.phase === 'complete' && info?.auto_update && mode === 'update' && !(status.warnings?.length)) {
          setFeedback({ message: '更新已完成，正在启动新版 Glide-Dock…', intent: 'success' });
          const closeDelay = prefersReducedMotion() ? 0 : 800;
          if (await waitMs(closeDelay)) {
            await setupWindow.close();
          }
          return;
        }
        if (status.phase === 'failed') {
          setReportedProgress(0);
          setCompleting(false);
          smoothCompleteRef.current = false;
          void invoke('set_window_compact', { compact: false }).catch(() => {});
        }
      } catch (error) {
        if (cancelled) return;
        setFeedback({ message: '正在重试读取操作状态：' + errorText(error), intent: 'warning' });
        timer = window.setTimeout(poll, 400);
      }
    };
    void poll();
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [token]);

  useEffect(() => {
    if (phase === 'running' || feedbackPaused || feedbackExiting) return;
    if (!feedback.message || !['error', 'warning'].includes(feedback.intent)) return;
    const timer = window.setTimeout(() => {
      dismissFeedback();
    }, 5000);
    return () => window.clearTimeout(timer);
  }, [feedback, phase, feedbackPaused, feedbackExiting]);

  function clearFeedbackImmediate() {
    setFeedback({ message: '', intent: 'info' });
  }

  function dismissFeedback() {
    if (!feedback.message || feedbackExiting) return;
    setFeedbackPaused(false);
    if (prefersReducedMotion()) {
      clearFeedbackImmediate();
      return;
    }
    setFeedbackExiting(true);
    if (feedbackExitTimerRef.current !== undefined) {
      window.clearTimeout(feedbackExitTimerRef.current);
    }
    feedbackExitTimerRef.current = window.setTimeout(() => {
      feedbackExitTimerRef.current = undefined;
      if (!disposedRef.current) {
        setFeedbackExiting(false);
        setFeedbackState({ message: '', intent: 'info' });
      }
    }, FEEDBACK_EXIT_MS);
  }

  function clearTransientFeedback() {
    if (feedback.message && !feedbackExiting && ['error', 'warning'].includes(feedback.intent)) {
      dismissFeedback();
    }
  }

  async function changeScope(next: Scope) {
    if (busyRef.current || mode !== 'install') return;
    const request = ++scopeRequest.current;
    clearTransientFeedback();
    setScope(next);
    try {
      const path = await invoke<string>('default_destination', { scope: next });
      if (request === scopeRequest.current) setInstallPath(path);
    } catch (error) {
      if (request === scopeRequest.current) setFeedback({ message: errorText(error), intent: 'error' });
    }
  }

  function changePath(path: string) {
    scopeRequest.current += 1;
    clearTransientFeedback();
    setInstallPath(path);
  }

  async function browse() {
    if (busyRef.current || browsingRef.current) return;
    browsingRef.current = true;
    setBrowsing(true);
    clearTransientFeedback();
    const request = ++scopeRequest.current;
    try {
      const path = await invoke<string | null>('browse_destination');
      if (path && request === scopeRequest.current) setInstallPath(path);
    } catch (error) { setFeedback({ message: errorText(error), intent: 'error' }); }
    finally {
      browsingRef.current = false;
      setBrowsing(false);
    }
  }

  function enterPage(next: Page, targetSubPage?: SetupSubPage) {
    setPage(next);
    if (targetSubPage) setSubPage(targetSubPage);
    if (phase === 'failed') setPhase('idle');
    clearFeedbackImmediate();
  }

  function navigate(next: Page) {
    if (!busyRef.current && pageOrder.indexOf(next) <= furthestPage) {
      enterPage(next, next === 'setup' ? subPage : undefined);
    }
  }

  function navigateSubPage(next: SetupSubPage) {
    if (busyRef.current || page !== 'setup') return;
    setSubPage(next);
    if (phase === 'failed') setPhase('idle');
    clearFeedbackImmediate();
  }

  function nextPage() {
    if (busyRef.current) return;
    if (page === 'location') {
      if (!destination.valid || checking) return;
      setFurthestPage(Math.max(furthestPage, 1));
      enterPage('setup', 'preferences');
      return;
    }
    if (page === 'setup') {
      const subIndex = setupSubOrder.indexOf(subPage);
      if (subIndex < setupSubOrder.length - 1) {
        navigateSubPage(setupSubOrder[subIndex + 1]);
      } else {
        setFurthestPage(Math.max(furthestPage, 2));
        enterPage('confirm');
      }
    }
  }

  function prevPage() {
    if (busyRef.current) return;
    if (page === 'confirm') {
      enterPage('setup', 'fonts');
      return;
    }
    if (page === 'setup') {
      const subIndex = setupSubOrder.indexOf(subPage);
      if (subIndex > 0) {
        navigateSubPage(setupSubOrder[subIndex - 1]);
      } else {
        enterPage('location');
      }
    }
  }

  function toggleApp(index: number, checked: boolean) {
    setSelected(previous => {
      const next = new Set(previous);
      if (checked) next.add(index); else next.delete(index);
      return next;
    });
  }
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const visibleApps = useMemo(
    () => (info?.apps ?? [])
      .map((app, index) => ({ app, index }))
      .filter(({ app }) => {
        if (appSourceFilter === 'desktop' && !app.source.includes('桌面')) return false;
        if (appSourceFilter === 'start' && app.source.includes('桌面')) return false;
        return (app.name + ' ' + app.source).toLocaleLowerCase().includes(normalizedQuery);
      }),
    [info?.apps, appSourceFilter, normalizedQuery],
  );
  function selectVisible() { setSelected(previous => new Set([...previous, ...visibleApps.map(({ index }) => index)])); }

  useEffect(() => {
    if (!info || mode !== 'install' || page !== 'setup' || subPage !== 'apps' || !info.apps.length) return;
    let cancelled = false;
    const statusMap = iconStatusRef.current;
    const pendingPaths: string[] = [];
    const seen = new Set<string>();
    for (const { app } of visibleApps) {
      const p = app.path;
      if (!p || seen.has(p)) continue;
      const status = statusMap.get(p) ?? 'idle';
      if (status !== 'idle') continue;
      seen.add(p);
      pendingPaths.push(p);
    }
    if (!pendingPaths.length) return;

    let inFlight: string[] = [];
    const revertLoading = (paths: string[]) => {
      for (const p of paths) {
        if (statusMap.get(p) === 'loading') statusMap.set(p, 'idle');
      }
    };

    const loadBatches = async () => {
      for (let i = 0; i < pendingPaths.length; i += 12) {
        if (cancelled) return;
        const batch = pendingPaths.slice(i, i + 12);
        inFlight = batch;
        batch.forEach(p => statusMap.set(p, 'loading'));
        try {
          const loaded = await invoke<Record<string, string>>('app_icons', { paths: batch });
          if (cancelled) return;
          const additions: Record<string, string> = {};
          for (const p of batch) {
            const url = loaded?.[p];
            if (url) {
              statusMap.set(p, 'loaded');
              additions[p] = url;
            } else {
              statusMap.set(p, 'failed');
            }
          }
          if (Object.keys(additions).length) {
            setAppIcons(previous => ({ ...previous, ...additions }));
          }
        } catch {
          if (cancelled) return;
          revertLoading(batch);
        } finally {
          inFlight = [];
        }
      }
    };
    void loadBatches();
    return () => {
      // Release this batch before the next filter reads the shared map.
      // Late completions must never reset another effect's loading state.
      cancelled = true;
      revertLoading(inFlight);
    };
  }, [info, mode, page, subPage, visibleApps]);

  async function refreshFonts(route: RouteMode = fontRouteMode) {
    const request = ++fontRequestRef.current;
    setFontsLoading(true);
    setFontsError('');
    try {
      const response = await invoke<FontCatalogResponse>('fetch_font_catalog', { routeMode: route });
      if (disposedRef.current || request !== fontRequestRef.current) return;
      const list = response.fonts ?? [];
      setFonts(list);
      setFontCatalogTag(response.tag ?? '');
      setFontCatalogSource(response.source ?? '');
      setFontsError('');
      if (list.length > 0) {
        const validIds = new Set(list.map(font => font.id));
        setSelectedFonts(previous => new Set(Array.from(previous).filter(id => validIds.has(id))));
      }
    } catch (error) {
      if (disposedRef.current || request !== fontRequestRef.current) return;
      setFontsError(errorText(error));
    } finally {
      if (!disposedRef.current && request === fontRequestRef.current) {
        setFontsLoading(false);
      }
    }
  }

  function changeFontRoute(next: RouteMode) {
    if (busyRef.current) return;
    setFontRouteMode(next);
    void refreshFonts(next);
  }

  function toggleFont(id: string, checked: boolean) {
    setSelectedFonts(previous => {
      const next = new Set(previous);
      if (checked) next.add(id); else next.delete(id);
      return next;
    });
  }
  const normalizedFontQuery = fontQuery.trim().toLocaleLowerCase();
  const visibleFonts = useMemo(
    () => fonts.filter(font => {
      if (fontLangFilter === 'zh' && font.language === 'en') return false;
      if (fontLangFilter === 'en' && font.language === 'zh') return false;
      const langLabel = font.language === 'zh' ? '中文' : font.language === 'en' ? '英文' : '中英';
      return (font.name + ' ' + font.id + ' ' + langLabel).toLocaleLowerCase().includes(normalizedFontQuery);
    }),
    [fonts, fontLangFilter, normalizedFontQuery],
  );
  const selectedFontsBytes = useMemo(
    () => fonts.reduce(
      (sum, font) => (selectedFonts.has(font.id) ? sum + (font.archive_bytes ?? 0) : sum),
      0,
    ),
    [fonts, selectedFonts],
  );
  function selectRecommendedFonts() {
    setSelectedFonts(previous => new Set([...previous, ...fonts.filter(font => font.bundled).map(font => font.id)]));
  }
  function selectVisibleFonts() {
    setSelectedFonts(previous => new Set([...previous, ...visibleFonts.map(font => font.id)]));
  }

  async function startOperation(command: string, args: Record<string, unknown>, operationMode: Mode = mode) {
    if (busyRef.current || !info) return;
    busyRef.current = true;
    setPending(true);
    setReportedProgress(0);
    setCompleting(false);
    smoothCompleteRef.current = false;
    lastProgress.current = 0;
    iconStatusRef.current.clear();
    setAppIcons({});
    const initialMessage = operationMode === 'uninstall'
      ? '正在准备卸载…'
      : scope === 'all-users'
        ? '等待管理员确认…'
        : operationMode === 'update'
          ? '正在准备更新…'
          : '正在准备安装…';
    setFeedback({ message: initialMessage, intent: 'info' });
    try {
      if (!prefersReducedMotion()) {
        setExitingChrome(true);
        if (!(await waitMs(CHROME_EXIT_MS))) return;
        setExitingChrome(false);
        setPhase('running');
        void invoke('set_window_compact', { compact: true }).catch(() => {});
        if (!(await waitMs(PROGRESS_SETTLE_MS))) return;
      } else {
        setExitingChrome(false);
        setPhase('running');
        void invoke('set_window_compact', { compact: true }).catch(() => {});
      }
      const operation = await invoke<string>(command, args);
      if (disposedRef.current) return;
      setToken(operation);
    } catch (error) {
      if (disposedRef.current) return;
      busyRef.current = false;
      setExitingChrome(false);
      setPhase('failed');
      setReportedProgress(0);
      setCompleting(false);
      smoothCompleteRef.current = false;
      void invoke('set_window_compact', { compact: false }).catch(() => {});
      setFeedback({ message: errorText(error), intent: 'error' });
    } finally {
      if (!disposedRef.current) setPending(false);
    }
  }

  async function beginInstall() {
    if (!destination.valid || checking || !canInstall || !info) return;
    const updating = mode === 'update';
    await startOperation('start_install', { options: {
      scope, install_directory: installPath.trim(), create_desktop_shortcut: !updating && desktopShortcut,
      enable_startup: !updating && startupEnabled, startup_mode: startupMode,
      launch_after_install: updating && !!info.auto_update, theme,
      selected_apps: updating ? [] : info.apps.filter((_, index) => selected.has(index)),
      selected_fonts: updating ? [] : Array.from(selectedFonts),
      font_route_mode: fontRouteMode,
      update: updating,
    }, update: updating }, updating ? 'update' : 'install');
  }

  async function beginUninstall() {
    if (busyRef.current) return;
    setUninstallOpen(false);
    setMode('uninstall');
    await startOperation('start_uninstall', { deletePersonalData }, 'uninstall');
  }

  async function launchAndClose() {
    if (launchingRef.current || busyRef.current) return;
    launchingRef.current = true;
    setLaunching(true);
    try {
      await invoke('launch_installed_app');
      await setupWindow.close();
    } catch (error) {
      if (!disposedRef.current) {
        setFeedback({ message: errorText(error), intent: 'error' });
      }
    } finally {
      launchingRef.current = false;
      if (!disposedRef.current) setLaunching(false);
    }
  }

  async function finishComplete() {
    if (mode !== 'uninstall' && !isAutoUpdate && launchOnFinish) {
      await launchAndClose();
    } else {
      await close();
    }
  }

  async function close() { if (!busyRef.current) await setupWindow.close(); }
  let primaryLabel = '正在读取…';
  let primaryDisabled = !info || busy;
  let primaryAction = nextPage;
  if (loadError) primaryLabel = '暂时无法继续';
  else if (busy) primaryLabel = mode === 'uninstall' ? '正在卸载…' : mode === 'update' ? '正在更新…' : '正在安装…';
  else if (info) {
    if (mode === 'uninstall') { primaryLabel = phase === 'failed' ? '重试卸载' : '确认卸载…'; primaryAction = () => setUninstallOpen(true); }
    else if (mode === 'update' || page === 'confirm') {
      primaryLabel = mode === 'update' ? (phase === 'failed' ? '重试更新' : info.auto_update ? '正在准备更新…' : '安装更新') : (phase === 'failed' ? '重试安装' : '开始安装');
      primaryDisabled = info.auto_update && phase !== 'failed' || !destination.valid || checking || !canInstall;
      primaryAction = () => { void beginInstall(); };
    } else if (page === 'location') {
      primaryLabel = '下一步';
      primaryDisabled = !destination.valid || checking;
    } else {
      primaryLabel = subPage === 'fonts' ? '查看安装清单' : '下一步';
    }
  }

  return {
    info, loadError, mode, page, subPage, furthestPage, scope, installPath, destination, checking, theme, startupEnabled,
    startupMode, desktopShortcut, selected, query, appSourceFilter, setAppSourceFilter,
    uninstallOpen, deletePersonalData, feedback, feedbackExiting, dismissFeedback, setFeedbackPaused, busy, exitingChrome, browsing, complete, isAutoUpdate, launchOnFinish, launching,
    hasToken: token !== null, reportedProgress, completing, notifySmoothComplete, phase, visibleApps, appIcons,
    fonts, fontCatalogTag, fontCatalogSource, fontsLoading, fontsError, fontRouteMode, selectedFontsBytes,
    selectedFonts, setSelectedFonts, fontQuery, setFontQuery, fontLangFilter, setFontLangFilter, visibleFonts,
    toggleFont, selectRecommendedFonts, selectVisibleFonts, refreshFonts, changeFontRoute,
    primaryLabel, primaryDisabled: primaryDisabled || browsing, primaryAction,
    changeScope, changePath, browse, navigate, navigateSubPage, prevPage, toggleApp, selectVisible, close, beginUninstall, finishComplete,
    setTheme, setStartupEnabled, setStartupMode, setDesktopShortcut, setLaunchOnFinish, setQuery,
    setSelected, setUninstallOpen, setDeletePersonalData,
  };
}
export type InstallerState = ReturnType<typeof useInstaller>;
