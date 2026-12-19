import { useEffect, useRef, useState } from 'react';
import { Checkmark16Regular, CheckmarkCircle48Regular } from '@fluentui/react-icons';
import { BrandMark } from './BrandMark';
import { FeedbackBanner } from './FeedbackBanner';
import type { Mode } from './backend';
import { createSmoothProgress, stepSmoothProgress } from './progressSmoothing';
import type { SmoothProgressState } from './progressSmoothing';
import type { InstallerState } from './useInstaller';

const STEP_COPY: Record<Mode, readonly string[]> = {
  install: [
    '正在解压核心文件...',
    '正在创建快捷方式与环境配置...',
    '即将完成，请稍候',
  ],
  update: [
    '正在校验并替换程序文件...',
    '正在同步快捷方式与运行环境...',
    '即将完成，请稍候',
  ],
  uninstall: [
    '正在移除程序文件...',
    '正在清理快捷方式与环境配置...',
    '即将完成，请稍候',
  ],
};

export function OperationStageView({
  state: s,
  completionTitle,
  showFeedbackDetails,
  autoUpdateRunning = false,
  onPauseFeedbackAutoDismiss,
  onResumeFeedbackAutoDismiss,
}: {
  state: InstallerState;
  completionTitle: string;
  showFeedbackDetails: boolean;
  autoUpdateRunning?: boolean;
  onPauseFeedbackAutoDismiss: () => void;
  onResumeFeedbackAutoDismiss: () => void;
}) {
  const isComplete = s.complete;
  const smoothRef = useRef<SmoothProgressState>(createSmoothProgress(0));
  const [displayProgress, setDisplayProgress] = useState(0);

  smoothRef.current.reported = Math.max(smoothRef.current.reported, s.reportedProgress);
  if (s.completing) {
    smoothRef.current.completing = true;
  }

  const reducedMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;

  useEffect(() => {
    if (s.phase !== 'running') {
      if (isComplete) {
        smoothRef.current.displayed = 100;
        smoothRef.current.reported = 100;
        smoothRef.current.completing = true;
        setDisplayProgress(100);
      } else {
        smoothRef.current = createSmoothProgress(0);
        setDisplayProgress(0);
      }
      return;
    }

    if (reducedMotion) {
      return;
    }

    let rafId = 0;
    let lastTime = performance.now();
    const tick = (now: number) => {
      const dt = (now - lastTime) / 1000;
      lastTime = now;
      const next = stepSmoothProgress(smoothRef.current, dt, { hasToken: s.hasToken, reducedMotion: false });
      if (next !== smoothRef.current.displayed) {
        smoothRef.current.displayed = next;
        setDisplayProgress(next);
      }
      if (smoothRef.current.completing && next >= 100) {
        s.notifySmoothComplete();
        return;
      }
      rafId = window.requestAnimationFrame(tick);
    };
    rafId = window.requestAnimationFrame(tick);
    return () => window.cancelAnimationFrame(rafId);
  }, [s.phase, s.hasToken, isComplete, reducedMotion, s.notifySmoothComplete]);

  useEffect(() => {
    if (s.phase !== 'running' || !reducedMotion) {
      return;
    }
    const next = stepSmoothProgress(smoothRef.current, 0, { hasToken: s.hasToken, reducedMotion: true });
    smoothRef.current.displayed = next;
    setDisplayProgress(next);
    if (smoothRef.current.completing && next >= 100) {
      s.notifySmoothComplete();
    }
  }, [s.phase, s.hasToken, s.reportedProgress, s.completing, reducedMotion, s.notifySmoothComplete]);

  const fillPercent = Math.max(0, Math.min(100, displayProgress));
  const percent = Math.round(fillPercent);
  const runningTitle = s.mode === 'uninstall'
    ? '正在卸载 Glide-Dock'
    : s.mode === 'update'
      ? '正在更新 Glide-Dock'
      : '正在安装 Glide-Dock';

  const steps = STEP_COPY[s.mode];
  const [stepIndex, setStepIndex] = useState(0);

  useEffect(() => {
    if (isComplete || s.phase !== 'running') {
      setStepIndex(0);
      return;
    }
    const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    if (reduced) {
      return;
    }
    const id = window.setInterval(() => {
      setStepIndex((prev) => (prev + 1) % steps.length);
    }, 2200);
    return () => window.clearInterval(id);
  }, [isComplete, s.phase, steps.length]);

  const progressStageIndex = fillPercent >= 75 ? 2 : fillPercent >= 35 ? 1 : 0;
  const activeSubtitle = steps[Math.max(stepIndex, progressStageIndex) % steps.length];

  return (
    <section
      key="operation-stage"
      id={isComplete ? 'completion-view' : autoUpdateRunning ? 'auto-update-page' : 'progress-page'}
      className={`operation-stage-page ${isComplete ? 'is-complete' : 'is-running'}`}
    >
      <div className={`operation-stage${s.mode === 'uninstall' ? ' is-uninstall' : ''}`}>
        <div
          className={`stage-emblem${s.mode !== 'uninstall' ? ' completion-emblem' : ''}`}
          aria-hidden="true"
        >
          <BrandMark size={64} className="stage-brand-mark" />
          {s.mode === 'uninstall' ? (
            <CheckmarkCircle48Regular className="completion-icon" />
          ) : (
            <span className="completion-check-badge"><Checkmark16Regular /></span>
          )}
        </div>

        <div className="stage-heading-slot">
          <h2
            className="stage-heading is-running-title"
            tabIndex={-1}
            aria-hidden={isComplete}
          >
            {runningTitle}
          </h2>
          <h2
            className="stage-heading is-complete-title"
            tabIndex={-1}
            aria-hidden={!isComplete}
          >
            {completionTitle}
          </h2>
        </div>

        <div
          className="stage-progress-collapse"
          aria-hidden={isComplete}
          {...(isComplete ? { inert: '' as unknown as boolean } : {})}
        >
          <div className="stage-progress-inner">
            <p key={activeSubtitle} className="stage-subtitle" role={isComplete ? undefined : 'status'} aria-live="polite">
              {activeSubtitle}
            </p>
            <div className="progress-bar-stack">
              <div
                id="progress-track"
                className="progress-track"
                role={isComplete ? undefined : 'progressbar'}
                aria-label={isComplete ? undefined : '操作进度'}
                aria-valuemin={isComplete ? undefined : 0}
                aria-valuemax={isComplete ? undefined : 100}
                aria-valuenow={isComplete ? undefined : percent}
              >
                <div className="progress-fill" style={{ width: `${fillPercent.toFixed(2)}%` }} />
              </div>
              <span className="progress-percent" aria-hidden="true">{percent}%</span>
            </div>
          </div>
        </div>

        {isComplete && showFeedbackDetails && (
          <FeedbackBanner
            message={s.feedback.message}
            intent={s.feedback.intent}
            exiting={s.feedbackExiting}
            className="stage-feedback-details"
            onDismiss={s.dismissFeedback}
            onPause={() => onPauseFeedbackAutoDismiss()}
            onResume={() => onResumeFeedbackAutoDismiss()}
          />
        )}
      </div>
    </section>
  );
}
