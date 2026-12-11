import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Button, Checkbox, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle,
  Dropdown, Field, FluentProvider, Input, MessageBar, MessageBarBody, Option, Radio, RadioGroup,
  Spinner, Switch, Tab, TabList, webDarkTheme, webLightTheme,
} from '@fluentui/react-components';
import type { Theme as FluentTheme } from '@fluentui/react-components';
import {
  Apps16Regular, ArrowLeft16Regular, ArrowRight16Regular, Checkmark16Regular,
  ChevronRight16Regular, Color16Regular, Delete16Regular, Desktop16Regular, Dismiss16Regular,
  ErrorCircle16Regular, FolderOpen16Regular, Power20Regular, Search16Regular,
  TextFont16Regular, Warning16Regular,
} from '@fluentui/react-icons';
import { BrandMark } from './BrandMark';
import { FeedbackBanner } from './FeedbackBanner';
import { LegalDialog } from './LegalDialog';
import type { LegalTab } from './LegalDialog';
import type { Page, RouteMode, Scope, SetupSubPage, StartupMode, Theme } from './backend';
import { OperationStageView } from './ProgressView';
import { useInstaller } from './useInstaller';
import type { AppSourceFilter, FeedbackIntent, FontLangFilter, InstallerState } from './useInstaller';
import '../setup.css';

const themeLabels: Record<Theme, string> = {
  system: '跟随系统',
  light: '浅色',
  dark: '深色',
};

const startupLabels: Record<StartupMode, string> = {
  task: '计划任务（推荐）',
  run: '兼容方式（注册表）',
};

function createInstallerTheme(dark: boolean): FluentTheme {
  const base = dark ? webDarkTheme : webLightTheme;
  const accent = dark ? '#4CA8FA' : '#0067C0';
  const accentHover = dark ? '#6BB8FC' : '#005A9E';
  const accentPressed = dark ? '#3396F0' : '#004C87';
  const accentFg = dark ? '#141414' : '#FFFFFF';
  const bgCanvas = dark ? '#141414' : '#FFFFFF';
  const bgSubtle = dark ? '#1B1B1B' : '#F7F7F7';
  const bgHover = dark ? '#242424' : '#EFEFEF';
  const bgActive = dark ? '#2E2E2E' : '#E5E5E5';
  const borderSubtle = dark ? '#262626' : '#E8E8E8';
  const borderDefault = dark ? '#3A3A3A' : '#D4D4D4';
  const borderStrong = dark ? '#5C5C5C' : '#A3A3A3';
  const fgPrimary = dark ? '#F5F5F5' : '#141414';
  const fgSecondary = dark ? '#B3B3B3' : '#525252';
  const fgMuted = dark ? '#858585' : '#737373';
  const fgDisabled = dark ? '#525252' : '#A3A3A3';

  return {
    ...base,
    fontFamilyBase: '"Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", "Microsoft YaHei", sans-serif',
    fontFamilyNumeric: '"Segoe UI Variable", "Segoe UI", sans-serif',
    fontSizeBase100: '12px',
    fontSizeBase200: '12px',
    fontSizeBase300: '14px',
    fontSizeBase400: '16px',
    fontSizeBase500: '16px',
    fontSizeBase600: '24px',
    lineHeightBase100: '16px',
    lineHeightBase200: '16px',
    lineHeightBase300: '20px',
    lineHeightBase400: '24px',
    lineHeightBase500: '24px',
    lineHeightBase600: '32px',
    colorBrandBackground: accent,
    colorBrandBackgroundHover: accentHover,
    colorBrandBackgroundPressed: accentPressed,
    colorBrandBackgroundSelected: accentPressed,
    colorBrandBackground2: bgSubtle,
    colorBrandBackground2Hover: bgHover,
    colorBrandBackground2Pressed: bgActive,
    colorBrandForeground1: accent,
    colorBrandForeground2: accent,
    colorBrandForegroundLink: accent,
    colorBrandForegroundLinkHover: accentHover,
    colorBrandForegroundLinkPressed: accentPressed,
    colorBrandStroke1: accent,
    colorBrandStroke2: accent,
    colorCompoundBrandBackground: accent,
    colorCompoundBrandBackgroundHover: accentHover,
    colorCompoundBrandBackgroundPressed: accentPressed,
    colorCompoundBrandForeground1: accent,
    colorCompoundBrandForeground1Hover: accentHover,
    colorCompoundBrandForeground1Pressed: accentPressed,
    colorCompoundBrandStroke: accent,
    colorCompoundBrandStrokeHover: accentHover,
    colorCompoundBrandStrokePressed: accentPressed,
    colorNeutralForegroundOnBrand: accentFg,
    colorNeutralBackground1: bgCanvas,
    colorNeutralBackground1Hover: bgHover,
    colorNeutralBackground1Pressed: bgActive,
    colorNeutralBackground1Selected: bgSubtle,
    colorNeutralBackground2: bgSubtle,
    colorNeutralBackground2Hover: bgHover,
    colorNeutralBackground2Pressed: bgActive,
    colorNeutralBackground3: bgSubtle,
    colorNeutralBackground4: bgHover,
    colorNeutralBackgroundDisabled: bgSubtle,
    colorNeutralForeground1: fgPrimary,
    colorNeutralForeground1Hover: fgPrimary,
    colorNeutralForeground1Pressed: fgPrimary,
    colorNeutralForeground2: fgSecondary,
    colorNeutralForeground2Hover: fgPrimary,
    colorNeutralForeground2Pressed: fgPrimary,
    colorNeutralForeground3: fgMuted,
    colorNeutralForeground3Hover: fgSecondary,
    colorNeutralForeground4: fgMuted,
    colorNeutralForegroundDisabled: fgDisabled,
    colorNeutralStroke1: borderDefault,
    colorNeutralStroke1Hover: borderStrong,
    colorNeutralStroke1Pressed: fgPrimary,
    colorNeutralStroke2: borderSubtle,
    colorNeutralStroke3: borderSubtle,
    colorNeutralStrokeAccessible: fgMuted,
    colorNeutralStrokeAccessibleHover: fgPrimary,
    colorNeutralStrokeAccessiblePressed: fgPrimary,
    colorNeutralStrokeDisabled: borderSubtle,
    colorStatusSuccessBackground1: bgSubtle,
    colorStatusSuccessBorder1: borderDefault,
    colorStatusSuccessForeground1: fgPrimary,
    colorStatusWarningBackground1: bgSubtle,
    colorStatusWarningBorder1: borderDefault,
    colorStatusWarningForeground1: fgPrimary,
    colorStatusDangerBackground1: bgSubtle,
    colorStatusDangerBackground3: fgPrimary,
    colorStatusDangerBorder1: borderDefault,
    colorStatusDangerBorder2: fgPrimary,
    colorStatusDangerForeground1: fgPrimary,
    colorStatusDangerForeground3: fgPrimary,
    colorPaletteRedBackground1: bgSubtle,
    colorPaletteRedBackground3: fgPrimary,
    colorPaletteRedBorder1: borderDefault,
    colorPaletteRedBorder2: fgPrimary,
    colorPaletteRedForeground1: fgPrimary,
    colorPaletteRedForeground3: fgPrimary,
    shadow2: 'none',
    shadow4: 'none',
    shadow8: 'none',
    shadow16: 'none',
    shadow2Brand: 'none',
    shadow4Brand: 'none',
    shadow8Brand: 'none',
    shadow16Brand: 'none',
  };
}

function StatusIcon({ intent }: { intent: FeedbackIntent }) {
  return (
    <span className="status-icon" aria-hidden="true">
      {intent === 'error'
        ? <ErrorCircle16Regular />
        : <Warning16Regular />}
    </span>
  );
}

function Titlebar({ state }: { state: InstallerState }) {
  const title = state.mode === 'uninstall' ? 'Glide-Dock 卸载程序' : 'Glide-Dock 安装程序';
  return (
    <header className="titlebar">
      <div className="brand-lockup" data-tauri-drag-region>
        <BrandMark size={16} className="brand-mark" />
        <span className="titlebar-name">{title}</span>
        {state.info && <span className="version" id="version">v{state.info.version}</span>}
      </div>
      <div className="titlebar-drag" data-tauri-drag-region />
      <div className="window-controls" aria-label="窗口控制">
        <Button
          id="close-button"
          className="close-button"
          appearance="subtle"
          size="small"
          aria-label="关闭"
          disabled={state.busy}
          onClick={() => { void state.close(); }}
        >
          <Dismiss16Regular aria-hidden="true" />
        </Button>
      </div>
    </header>
  );
}

const steps: { page: Page; label: string }[] = [
  { page: 'location', label: '安装位置' },
  { page: 'setup', label: '个性化设置' },
  { page: 'confirm', label: '准备安装' },
];

function Sidebar({ state, hidden }: { state: InstallerState; hidden: boolean }) {
  const active = steps.findIndex(step => step.page === state.page);
  const showSteps = state.mode === 'install' && !!state.info;
  return (
    <aside className="sidebar" inert={hidden} aria-hidden={hidden}>
      {showSteps ? (
        <nav className="steps" id="install-steps" aria-label="安装步骤">
          <TabList
            vertical
            selectedValue={state.page}
            onTabSelect={(_, data) => state.navigate(data.value as Page)}
            size="large"
            appearance="subtle"
          >
            {steps.map((step, index) => {
              const stepState = index < active ? 'is-completed' : index === active ? 'is-active' : 'is-upcoming';
              return (
                <Tab
                  className={'step-tab ' + stepState}
                  id={'step-' + step.page}
                  key={step.page}
                  value={step.page}
                  disabled={state.busy || index > state.furthestPage}
                  aria-current={index === active ? 'step' : undefined}
                  icon={
                    <span className={'step-marker-wrap ' + stepState + (index < steps.length - 1 ? ' has-connector' : '')}>
                      <span className={'step-marker ' + stepState}>
                        {index < active ? <Checkmark16Regular data-completed-step="true" /> : index + 1}
                      </span>
                    </span>
                  }
                >
                  <span className="step-label">{step.label}</span>
                </Tab>
              );
            })}
          </TabList>
        </nav>
      ) : (
        <div className="sidebar-mode">
          <span className="sidebar-mode-title">
            {state.mode === 'uninstall' ? '卸载程序' : '更新程序'}
          </span>
        </div>
      )}
      {showSteps && (
        <div className="sidebar-footer">
          <span>第 {Math.max(active, 0) + 1} / {steps.length} 步</span>
        </div>
      )}
    </aside>
  );
}

function PageHeading({ title, subtitle }: { title: string; subtitle?: string }) {
  return (
    <div className="page-intro">
      <h2 className="page-title" tabIndex={-1}>{title}</h2>
      {subtitle && <p className="page-subtitle">{subtitle}</p>}
    </div>
  );
}

function LegalNoticeBar({
  disabled,
  actionText,
  onOpenLegal,
}: {
  disabled: boolean;
  actionText: string;
  onOpenLegal: (tab: LegalTab) => void;
}) {
  return (
    <p className="legal-notice-bar">
      <span>{actionText}即表示同意</span>
      <button
        type="button"
        className="legal-inline-link"
        disabled={disabled}
        onClick={() => onOpenLegal('terms')}
      >
        《用户协议》
      </button>
      <span>、</span>
      <button
        type="button"
        className="legal-inline-link"
        disabled={disabled}
        onClick={() => onOpenLegal('privacy')}
      >
        《隐私政策》
      </button>
      <span>与</span>
      <button
        type="button"
        className="legal-inline-link"
        disabled={disabled}
        onClick={() => onOpenLegal('licenses')}
      >
        《开源许可》
      </button>
      <span>。</span>
    </p>
  );
}

function Location({
  state: s,
  onOpenLegal,
}: {
  state: InstallerState;
  onOpenLegal: (tab: LegalTab) => void;
}) {
  const cleanMsg = s.destination.message.replace(/。$/, '');
  const pathMessage = cleanMsg + (s.destination.space ? ' · ' + s.destination.space : '');
  return (
    <section key="location" className="page location-page" id="location-page">
      <PageHeading title="安装位置" />
      <div className="location-form">
        <Field label="安装范围">
          <RadioGroup
            name="scope"
            value={s.scope}
            className="scope-picker"
            disabled={s.busy}
            onChange={(_, data) => { void s.changeScope(data.value as Scope); }}
          >
            <Radio
              value="current-user"
              label={
                <span className="radio-copy">
                  <span className="radio-title">仅为我安装</span>
                  <span className="radio-meta">仅当前 Windows 账户可用，无需管理员权限</span>
                </span>
              }
            />
            <Radio
              value="all-users"
              label={
                <span className="radio-copy">
                  <span className="radio-title">为所有用户安装</span>
                  <span className="radio-meta">安装到系统目录，安装时请求管理员权限</span>
                </span>
              }
            />
          </RadioGroup>
        </Field>
        <Field
          label="安装文件夹"
          validationState={!s.checking && !s.destination.valid ? 'error' : 'none'}
          validationMessage={pathMessage}
        >
          <div className="path-row">
            <Input
              id="install-path"
              value={s.installPath}
              onChange={(_, data) => s.changePath(data.value)}
              spellCheck={false}
              autoComplete="off"
              disabled={s.busy}
              aria-label="安装文件夹"
            />
            <Button
              id="browse-button"
              icon={<FolderOpen16Regular />}
              disabled={s.busy || s.browsing}
              aria-busy={s.browsing}
              onClick={() => { void s.browse(); }}
            >
              浏览…
            </Button>
          </div>
        </Field>
        <div className="shortcut-option">
          <span className="row-icon" aria-hidden="true"><Desktop16Regular /></span>
          <Checkbox
            id="desktop-shortcut"
            className="shortcut-checkbox"
            label="在桌面创建快捷方式"
            checked={s.desktopShortcut}
            disabled={s.busy}
            onChange={(_, data) => s.setDesktopShortcut(!!data.checked)}
          />
        </div>
        <LegalNoticeBar disabled={s.busy} actionText="继续安装" onOpenLegal={onOpenLegal} />
      </div>
    </section>
  );
}

function SetupSubnav({ state: s }: { state: InstallerState }) {
  const items: { id: SetupSubPage; label: string; count?: number; icon: React.ReactNode }[] = [
    { id: 'preferences', label: '外观与启动', icon: <Color16Regular /> },
    { id: 'apps', label: '常用应用', count: s.selected.size, icon: <Apps16Regular /> },
    { id: 'fonts', label: '可选字体', count: s.selectedFonts.size, icon: <TextFont16Regular /> },
  ];
  return (
    <div className="setup-subnav" id="setup-subnav" role="tablist" aria-label="个性化设置子页面">
      {items.map(item => {
        const active = s.subPage === item.id;
        return (
          <button
            key={item.id}
            id={'subtab-' + item.id}
            type="button"
            role="tab"
            aria-selected={active}
            className={'subnav-item' + (active ? ' is-active' : '')}
            disabled={s.busy}
            onClick={() => s.navigateSubPage(item.id)}
          >
            <span className="subnav-icon" aria-hidden="true">{item.icon}</span>
            <span>{item.label}</span>
            {typeof item.count === 'number' && item.count > 0 && (
              <span className="subnav-count">{item.count}</span>
            )}
          </button>
        );
      })}
    </div>
  );
}

function PreferencesSubPage({ state: s }: { state: InstallerState }) {
  return (
    <div key="sub-preferences" className="subpage" id="setup-page">
      <div className="preference-list">
        <div className="preference-row">
          <span className="row-icon" aria-hidden="true"><Color16Regular /></span>
          <div className="preference-copy">
            <span className="preference-label">颜色主题</span>
            <span className="preference-meta">Dock 界面的默认深浅配色</span>
          </div>
          <Dropdown
            id="theme-select"
            className="preference-dropdown"
            aria-label="Dock 颜色主题"
            value={themeLabels[s.theme]}
            selectedOptions={[s.theme]}
            disabled={s.busy}
            onOptionSelect={(_, data) => {
              if (data.optionValue) s.setTheme(data.optionValue as Theme);
            }}
          >
            <Option value="system">跟随系统</Option>
            <Option value="light">浅色</Option>
            <Option value="dark">深色</Option>
          </Dropdown>
        </div>
        <div className="preference-row">
          <span className="row-icon" aria-hidden="true"><Power20Regular /></span>
          <div className="preference-copy">
            <span className="preference-label">登录时自动启动</span>
            <span className="preference-meta">登录 Windows 时自动运行</span>
          </div>
          <Switch
            id="startup-enabled"
            className="preference-switch"
            aria-label="登录 Windows 时自动启动"
            checked={s.startupEnabled}
            disabled={s.busy}
            onChange={(_, data) => s.setStartupEnabled(data.checked)}
          />
          {s.startupEnabled && (
            <div className="startup-detail">
              <span className="startup-detail-label">启动方式</span>
              <Dropdown
                id="startup-mode"
                className="preference-dropdown"
                aria-label="启动方式"
                value={startupLabels[s.startupMode]}
                selectedOptions={[s.startupMode]}
                disabled={s.busy}
                onOptionSelect={(_, data) => {
                  if (data.optionValue) s.setStartupMode(data.optionValue as StartupMode);
                }}
              >
                <Option value="task">计划任务（推荐）</Option>
                <Option value="run">兼容方式（注册表）</Option>
              </Dropdown>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function AppsSubPage({ state: s }: { state: InstallerState }) {
  const filters: { id: AppSourceFilter; label: string }[] = [
    { id: 'all', label: '全部' },
    { id: 'start', label: '开始菜单' },
    { id: 'desktop', label: '桌面' },
  ];
  return (
    <div key="sub-apps" className="subpage" id="apps-page">
      <div className="picker-shell" id="recommended-apps">
        <div className="picker-toolbar">
          <Input
            id="app-search"
            type="search"
            contentBefore={<Search16Regular />}
            placeholder="搜索应用"
            aria-label="搜索应用"
            value={s.query}
            disabled={s.busy}
            onChange={(_, data) => s.setQuery(data.value)}
          />
          <div className="filter-pills" role="group" aria-label="按来源筛选">
            {filters.map(item => (
              <button
                key={item.id}
                type="button"
                className={'filter-pill' + (s.appSourceFilter === item.id ? ' is-active' : '')}
                disabled={s.busy}
                onClick={() => s.setAppSourceFilter(item.id)}
              >
                {item.label}
              </button>
            ))}
          </div>
        </div>
        <div className="picker-actions-bar">
          <span className="picker-count" id="app-scan-count">
            共 {s.info?.apps.length ?? 0} 个 · 已选 {s.selected.size} 个
          </span>
          <div className="picker-actions">
            <Button id="select-apps" appearance="subtle" size="small" disabled={s.busy || !s.visibleApps.length} onClick={s.selectVisible}>全选当前</Button>
            <Button id="clear-apps" appearance="subtle" size="small" disabled={s.busy || !s.selected.size} onClick={() => s.setSelected(new Set())}>清空</Button>
          </div>
        </div>
        <div className="card-grid app-grid" id="app-list" role="group" aria-label="本机可添加的应用">
          {s.visibleApps.map(({ app, index }) => {
            const checked = s.selected.has(index);
            const iconUrl = s.appIcons[app.path];
            const fallbackChar = app.name.trim().charAt(0).toUpperCase() || 'A';
            return (
              <div key={index} className={'choice-row app-row' + (checked ? ' is-selected' : '')} title={app.name + '\n' + app.path}>
                <Checkbox
                  className="app-icon-checkbox"
                  labelPosition="before"
                  checked={checked}
                  disabled={s.busy}
                  aria-label={'添加 ' + app.name + ' 到 Dock'}
                  onChange={(_, data) => s.toggleApp(index, !!data.checked)}
                  label={
                    <span className="app-row-body">
                      {iconUrl ? (
                        <img className="app-icon-img" src={iconUrl} alt="" />
                      ) : (
                        <span className="app-icon-fallback" aria-hidden="true">{fallbackChar}</span>
                      )}
                      <span className="choice-copy">
                        <span className="choice-title">{app.name}</span>
                        <span className="choice-meta">{app.source}</span>
                      </span>
                    </span>
                  }
                />
              </div>
            );
          })}
          {!s.visibleApps.length && (
            <p className="empty-state">{s.info?.apps.length ? '没有匹配的应用。' : '未发现可添加的应用。'}</p>
          )}
        </div>
      </div>
    </div>
  );
}

function formatBytes(bytes: number): string {
  if (bytes <= 0) return '';
  if (bytes >= 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB';
  return Math.max(1, Math.round(bytes / 1024)) + ' KB';
}

function FontsSubPage({ state: s }: { state: InstallerState }) {
  const filters: { id: FontLangFilter; label: string }[] = [
    { id: 'all', label: '全部' },
    { id: 'zh', label: '中文' },
    { id: 'en', label: '英文' },
  ];
  const routes: { id: RouteMode; label: string }[] = [
    { id: 'smart', label: '智能优选' },
    { id: 'cnb', label: 'CNB' },
    { id: 'github', label: 'GitHub' },
  ];
  const sourceLabel = s.fontsLoading
    ? '正在获取云端目录…'
    : s.fontCatalogSource
      ? `${s.fontCatalogSource}${s.fontCatalogTag ? ' · ' + s.fontCatalogTag : ''}`
      : '云端字体目录';
  const totalSizeLabel = s.selectedFontsBytes > 0 ? `（约 ${formatBytes(s.selectedFontsBytes)}）` : '';
  return (
    <div key="sub-fonts" className="subpage" id="fonts-page">
      <div className="picker-shell" id="optional-fonts">
        <div className="picker-toolbar">
          <Input
            id="font-search"
            type="search"
            contentBefore={<Search16Regular />}
            placeholder="搜索字体"
            aria-label="搜索字体"
            value={s.fontQuery}
            disabled={s.busy}
            onChange={(_, data) => s.setFontQuery(data.value)}
          />
          <div className="filter-pills" role="group" aria-label="按语言筛选">
            {filters.map(item => (
              <button
                key={item.id}
                type="button"
                className={'filter-pill' + (s.fontLangFilter === item.id ? ' is-active' : '')}
                disabled={s.busy}
                onClick={() => s.setFontLangFilter(item.id)}
              >
                {item.label}
              </button>
            ))}
          </div>
        </div>
        <div className="font-source-bar">
          <div className="filter-pills" role="group" aria-label="字体下载线路">
            {routes.map(route => (
              <button
                key={route.id}
                id={'font-route-' + route.id}
                type="button"
                className={'filter-pill' + (s.fontRouteMode === route.id ? ' is-active' : '')}
                disabled={s.busy}
                onClick={() => s.changeFontRoute(route.id)}
              >
                {route.label}
              </button>
            ))}
          </div>
          <div className="font-source-meta">
            <span className="picker-count" id="font-source-status">{sourceLabel}</span>
            <Button
              id="refresh-fonts"
              appearance="subtle"
              size="small"
              disabled={s.busy || s.fontsLoading}
              onClick={() => { void s.refreshFonts(); }}
            >
              刷新
            </Button>
          </div>
        </div>
        <div className="picker-actions-bar">
          <span className="picker-count" id="font-select-count">
            共 {s.fonts.length} 套 · 已选 {s.selectedFonts.size} 套{totalSizeLabel}
          </span>
          <div className="picker-actions">
            <Button id="select-recommended-fonts" appearance="subtle" size="small" disabled={s.busy || !s.fonts.length} onClick={s.selectRecommendedFonts}>推荐轻量</Button>
            <Button id="select-fonts" appearance="subtle" size="small" disabled={s.busy || !s.visibleFonts.length} onClick={s.selectVisibleFonts}>全选</Button>
            <Button id="clear-fonts" appearance="subtle" size="small" disabled={s.busy || !s.selectedFonts.size} onClick={() => s.setSelectedFonts(new Set())}>清空</Button>
          </div>
        </div>
        <div className="card-grid font-grid" id="font-list" role="group" aria-label="可选字体包列表">
          {s.fontsLoading && s.fonts.length === 0 ? (
            <div className="empty-state font-loading-state">
              <Spinner size="small" label="正在从云端获取字体目录…" />
            </div>
          ) : s.fontsError && s.fonts.length === 0 ? (
            <div className="empty-state font-error-state" id="font-catalog-error">
              <p>无法获取云端字体目录：{s.fontsError}</p>
              <p className="muted-note">可跳过此步骤，安装完成后在设置中随时下载。</p>
              <Button id="retry-fonts" size="small" onClick={() => { void s.refreshFonts(); }}>重新获取</Button>
            </div>
          ) : (
            <>
              {s.visibleFonts.map(font => {
                const checked = s.selectedFonts.has(font.id);
                const langLabel = font.language === 'zh' ? '中文' : font.language === 'en' ? '英文' : '中英';
                const sizeText = font.archive_bytes ? formatBytes(font.archive_bytes) : '';
                const metaText = [langLabel, font.bundled ? '推荐轻量' : '', sizeText].filter(Boolean).join(' · ');
                return (
                  <div key={font.id} className={'choice-row font-row' + (checked ? ' is-selected' : '')}>
                    <Checkbox
                      className="choice-checkbox"
                      checked={checked}
                      disabled={s.busy}
                      aria-label={'下载字体 ' + font.name}
                      onChange={(_, data) => s.toggleFont(font.id, !!data.checked)}
                      label={
                        <span className="choice-copy">
                          <span className="choice-title">{font.name}</span>
                          <span className="choice-meta">{metaText}</span>
                        </span>
                      }
                    />
                  </div>
                );
              })}
              {!s.visibleFonts.length && <p className="empty-state">没有匹配的字体。</p>}
            </>
          )}
        </div>
      </div>
    </div>
  );
}

function SetupStep({ state: s }: { state: InstallerState }) {
  return (
    <section className="page setup-step-page" id="setup-step-shell">
      <PageHeading title="个性化设置" />
      <SetupSubnav state={s} />
      {s.subPage === 'preferences' ? <PreferencesSubPage state={s} />
        : s.subPage === 'apps' ? <AppsSubPage state={s} />
        : <FontsSubPage state={s} />}
    </section>
  );
}

function EnvironmentChecks({ state }: { state: InstallerState }) {
  return (
    <ul className="environment-checks">
      {state.info?.checks.map((check, index) => (
        <li key={index}>
          <span className="status-icon" aria-hidden="true">
            {check.passed ? <Checkmark16Regular /> : <ErrorCircle16Regular />}
          </span>
          <span className="check-copy">
            <strong>{check.name}</strong> {check.message}
          </span>
        </li>
      ))}
    </ul>
  );
}

function Confirmation({
  state: s,
  onOpenLegal,
}: {
  state: InstallerState;
  onOpenLegal: (tab: LegalTab) => void;
}) {
  const updating = s.mode === 'update';
  const apps = s.info?.apps.filter((_, index) => s.selected.has(index)) ?? [];
  const fonts = s.fonts.filter(font => s.selectedFonts.has(font.id));
  const selectedFontNames = Array.from(s.selectedFonts);
  const fontCount = fonts.length || selectedFontNames.length;
  const fontSizeSummary = s.selectedFontsBytes > 0 ? `（约 ${formatBytes(s.selectedFontsBytes)}）` : '';
  const fontSummary = updating
    ? '保留现有字体'
    : fontCount
      ? fontCount + ' 套' + fontSizeSummary + '：' + (fonts.length ? fonts.slice(0, 2).map(font => font.name).join('、') : selectedFontNames.slice(0, 2).join('、')) + (fontCount > 2 ? '…' : '')
      : '暂不下载';
  const details = [
    ...(updating ? [['已安装版本', s.info?.existing?.version ?? '无法识别'], ['安装包版本', s.info?.version ?? '']] : []),
    ['安装到', s.installPath.trim()],
    ['安装范围', s.scope === 'all-users' ? '所有用户' : '当前账户'],
    ['颜色主题', updating ? '保留当前设置' : themeLabels[s.theme]],
    ['登录启动', updating ? '保留当前设置' : !s.startupEnabled ? '关闭' : startupLabels[s.startupMode]],
    ['桌面快捷方式', updating ? '保留现状' : s.desktopShortcut ? '创建' : '不创建'],
    ['加入 Dock', updating ? '保留现有条目' : apps.length ? apps.length + ' 个：' + apps.slice(0, 3).map(app => app.name).join('、') + (apps.length > 3 ? '…' : '') : '暂不添加'],
    ['下载字体', fontSummary],
  ];
  return (
    <section key="confirm" className="page" id="confirm-page">
      <PageHeading
        title={updating ? s.info?.update_eligibility?.title ?? '无法判断已安装版本' : '准备安装'}
        subtitle={updating ? s.info?.update_eligibility?.message : undefined}
      />
      <dl className="install-summary">
        {details.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd id={label === '安装到' ? 'summary-path' : undefined}>{value}</dd>
          </div>
        ))}
      </dl>
      <div className="preflight">
        <h3 className="section-title">安装环境</h3>
        <EnvironmentChecks state={s} />
      </div>
      {!s.info?.payload_ready && (
        <MessageBar intent="error">
          <MessageBarBody>此构建未包含安装文件，请使用发布打包脚本生成的安装程序。</MessageBarBody>
        </MessageBar>
      )}
      {!s.checking && !s.destination.valid && s.destination.message && (!updating || s.info?.update_eligibility?.allowed) && (
        <MessageBar intent="error">
          <MessageBarBody>{s.destination.message}</MessageBarBody>
        </MessageBar>
      )}
      {s.scope === 'all-users' && <p className="muted-note">此操作会请求 Windows 管理员确认。</p>}
      <LegalNoticeBar
        disabled={s.busy}
        actionText={updating ? '继续更新' : '开始安装'}
        onOpenLegal={onOpenLegal}
      />
    </section>
  );
}

function AutomaticUpdatePage({ state: s }: { state: InstallerState }) {
  const checksFailed = s.info?.checks.some(check => !check.passed) ?? false;
  return (
    <section key="auto-update" className="page" id="auto-update-page">
      <PageHeading
        title={s.phase === 'failed' ? '更新未能开始' : '正在准备自动更新'}
        subtitle={s.feedback.message || undefined}
      />
      <dl className="install-summary">
        <div><dt>当前版本</dt><dd>{s.info?.existing?.version ?? '未知'}</dd></div>
        <div><dt>目标版本</dt><dd>{s.info?.version ?? ''}</dd></div>
        <div><dt>安装位置</dt><dd id="summary-path">{s.installPath}</dd></div>
        <div><dt>设置与 Dock 条目</dt><dd>保留</dd></div>
      </dl>
      {s.checking && <Spinner size="small" label="正在检查更新条件…" />}
      {!s.info?.payload_ready && (
        <MessageBar intent="error"><MessageBarBody>安装包资源不完整，无法执行更新。请重新下载完整的安装包。</MessageBarBody></MessageBar>
      )}
      {s.info?.update_eligibility && !s.info.update_eligibility.allowed && (
        <MessageBar intent="error"><MessageBarBody>{s.info.update_eligibility.message}</MessageBarBody></MessageBar>
      )}
      {!s.checking && !s.destination.valid && s.destination.message && (
        <MessageBar intent="error"><MessageBarBody>{s.destination.message}</MessageBarBody></MessageBar>
      )}
      {checksFailed && <div className="preflight"><EnvironmentChecks state={s} /></div>}
      {s.scope === 'all-users' && <p className="muted-note">此更新需要 Windows 管理员确认。</p>}
    </section>
  );
}

function UninstallPage({ state: s }: { state: InstallerState }) {
  return (
    <section key="uninstall" className="page management-page" id="uninstall-view">
      <BrandMark size={48} className="uninstall-mark" />
      <PageHeading title="卸载 Glide-Dock" subtitle={s.info?.existing?.install_directory} />
      <p className="page-subtitle">卸载会移除程序文件和快捷方式，默认保留当前账户的设置、Dock 条目和日志。</p>
      <div className="manage-actions">
        <Button
          id="uninstall-action"
          className="manage-action"
          icon={<Delete16Regular />}
          disabled={s.busy}
          onClick={() => s.setUninstallOpen(true)}
        >
          <span className="action-copy">
            <span className="action-title">卸载 Glide-Dock</span>
          </span>
          <ChevronRight16Regular />
        </Button>
      </div>
    </section>
  );
}

function UninstallDialog({ state: s }: { state: InstallerState }) {
  return (
    <Dialog open={s.uninstallOpen} onOpenChange={(_, data) => { if (!s.busy) s.setUninstallOpen(data.open); }}>
      <DialogSurface id="uninstall-dialog">
        <DialogBody>
          <DialogTitle>卸载 Glide-Dock</DialogTitle>
          <DialogContent className="uninstall-content">
            <p className="dialog-copy">将移除程序文件。保留个人数据后，日后重新安装仍可继续使用原有配置。</p>
            <Checkbox
              id="delete-personal-data"
              label="同时删除当前账户的设置、Dock 条目和日志"
              checked={s.deletePersonalData}
              disabled={s.busy}
              onChange={(_, data) => s.setDeletePersonalData(!!data.checked)}
            />
            {s.deletePersonalData && (
              <MessageBar intent="warning">
                <MessageBarBody>个人数据删除后无法恢复。</MessageBarBody>
              </MessageBar>
            )}
          </DialogContent>
          <DialogActions>
            <Button onClick={() => s.setUninstallOpen(false)} disabled={s.busy}>取消</Button>
            <Button
              id="confirm-uninstall"
              appearance="primary"
              className="danger-action"
              disabled={s.busy}
              onClick={() => { void s.beginUninstall(); }}
            >
              确认卸载
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

export default function App() {
  const state = useInstaller();
  const [dark, setDark] = useState(() => window.matchMedia('(prefers-color-scheme: dark)').matches);
  const [legalOpen, setLegalOpen] = useState(false);
  const [legalTab, setLegalTab] = useState<LegalTab>('terms');
  const content = useRef<HTMLElement>(null);
  const fluentTheme = useMemo(() => createInstallerTheme(dark), [dark]);

  const openLegal = (tab: LegalTab) => {
    setLegalTab(tab);
    setLegalOpen(true);
  };

  useEffect(() => {
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    const change = () => setDark(media.matches);
    media.addEventListener('change', change);
    return () => media.removeEventListener('change', change);
  }, []);

  const loaded = !!state.info;
  useEffect(() => {
    content.current?.scrollTo({ top: 0 });
    if (!state.uninstallOpen) {
      content.current?.querySelector<HTMLElement>('h2:not([aria-hidden="true"])')?.focus({ preventScroll: true });
    }
  }, [state.page, state.subPage, state.mode, state.phase, state.complete, state.uninstallOpen, loaded]);

  const showFeedbackDetails = !state.loadError && ['error', 'warning'].includes(state.feedback.intent);
  const footerMessage = showFeedbackDetails
    ? state.feedbackExiting
      ? ''
      : state.feedback.intent === 'error'
        ? '操作未完成，请查看详细信息后重试。'
        : '请查看提示。'
    : state.feedback.message;
  const completionTitle = state.mode === 'uninstall' ? '卸载已完成' : state.mode === 'update' ? '更新已完成' : '安装已完成';
  const isRunning = state.phase === 'running';
  const hideSidebar = isRunning || state.complete;
  const hideFooter = isRunning;
  const isCentered = isRunning || state.complete;

  return (
    <FluentProvider
      theme={fluentTheme}
      applyStylesToPortals
      className="setup-provider"
      data-theme={dark ? 'dark' : 'light'}
    >
      <div
        className={
          'setup-window'
          + (state.exitingChrome ? ' is-exiting-chrome' : '')
          + (hideSidebar ? ' is-sidebar-hidden' : '')
          + (hideFooter ? ' is-footer-hidden' : '')
          + (isRunning ? ' is-running' : '')
        }
      >
        <Titlebar state={state} />
        <div className="setup-body">
          <Sidebar state={state} hidden={hideSidebar || state.exitingChrome} />
          <div className="workspace">
            <main
              ref={content}
              className={'content' + (isCentered ? ' is-centered' : '')}
              id="main-content"
              tabIndex={0}
              aria-busy={state.busy}
            >
              {state.loadError ? (
                <section key="error" className="page">
                  <PageHeading title="暂时无法继续" subtitle="安装信息未能加载。" />
                  <MessageBar intent="error"><MessageBarBody>{state.loadError}</MessageBarBody></MessageBar>
                  <div><Button onClick={() => window.location.reload()}>重新检查</Button></div>
                </section>
              ) : !state.info ? (
                <div className="loading-state"><Spinner size="small" label="正在检查安装信息…" /></div>
              ) : state.phase === 'running' || state.complete ? (
                <OperationStageView
                  state={state}
                  completionTitle={completionTitle}
                  showFeedbackDetails={showFeedbackDetails}
                  autoUpdateRunning={state.mode === 'update' && !!state.info.auto_update && !state.complete}
                  onPauseFeedbackAutoDismiss={() => state.setFeedbackPaused(true)}
                  onResumeFeedbackAutoDismiss={() => state.setFeedbackPaused(false)}
                />
              ) : state.mode === 'update' && state.info.auto_update ? (
                <AutomaticUpdatePage state={state} />
              ) : state.mode === 'uninstall' ? (
                <UninstallPage state={state} />
              ) : state.mode === 'update' || state.page === 'confirm' ? (
                <Confirmation state={state} onOpenLegal={openLegal} />
              ) : state.page === 'setup' ? (
                <SetupStep state={state} />
              ) : (
                <Location state={state} onOpenLegal={openLegal} />
              )}
              {showFeedbackDetails && !state.complete && state.phase !== 'running' && (
                <FeedbackBanner
                  message={state.feedback.message}
                  intent={state.feedback.intent}
                  exiting={state.feedbackExiting}
                  onDismiss={state.dismissFeedback}
                  onPause={() => state.setFeedbackPaused(true)}
                  onResume={() => state.setFeedbackPaused(false)}
                />
              )}
            </main>
            <div className="footer-shell" inert={hideFooter || state.exitingChrome} aria-hidden={hideFooter || state.exitingChrome}>
              <div className="footer-inner">
                <div className="footer-divider" />
                <footer className="footer">
                  <div className="footer-status" role="status" aria-live="polite">
                    {state.complete ? (
                      state.mode !== 'uninstall' && (
                        state.isAutoUpdate ? (
                          <span className="footer-message-text">
                            {showFeedbackDetails ? '更新已完成，请查看上方提示。' : '新版 Glide-Dock 正在启动…'}
                          </span>
                        ) : (
                          <Checkbox
                            id="launch-on-finish"
                            label="启动 Glide-Dock"
                            checked={state.launchOnFinish}
                            disabled={state.launching}
                            onChange={(_, data) => state.setLaunchOnFinish(!!data.checked)}
                          />
                        )
                      )
                    ) : footerMessage && (
                      <div className="status-line">
                        {showFeedbackDetails && <StatusIcon intent={state.feedback.intent} />}
                        <span
                          id={state.phase === 'running' ? undefined : 'operation-message'}
                          className="footer-message-text"
                          title={state.feedback.message}
                        >
                          {footerMessage}
                        </span>
                      </div>
                    )}
                  </div>
                  <div className="footer-actions">
                    {state.mode === 'install' && state.page !== 'location' && !state.complete && (
                      <Button
                        id="back-button"
                        icon={<ArrowLeft16Regular />}
                        disabled={state.busy}
                        onClick={state.prevPage}
                      >
                        返回
                      </Button>
                    )}
                    <Button
                      id="primary-button"
                      appearance="primary"
                      disabled={state.complete ? state.launching : state.primaryDisabled}
                      onClick={state.complete ? () => { void state.finishComplete(); } : state.primaryAction}
                      icon={!state.complete && !state.busy && ['下一步', '查看安装清单'].includes(state.primaryLabel) ? <ArrowRight16Regular /> : undefined}
                      iconPosition="after"
                    >
                      {state.complete
                        ? (state.mode === 'uninstall' || state.isAutoUpdate ? '关闭' : state.launching ? '正在启动…' : '完成')
                        : state.primaryLabel}
                    </Button>
                  </div>
                </footer>
              </div>
            </div>
          </div>
        </div>
        <UninstallDialog state={state} />
        <LegalDialog
          open={legalOpen}
          tab={legalTab}
          onTabChange={setLegalTab}
          onClose={() => setLegalOpen(false)}
        />
      </div>
    </FluentProvider>
  );
}
