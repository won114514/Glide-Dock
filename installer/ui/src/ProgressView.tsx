import { MessageBar, MessageBarBody } from '@fluentui/react-components';
import { Checkmark16Regular, CheckmarkCircle48Regular, SpinnerIos16Regular } from '@fluentui/react-icons';
import { BrandMark } from './BrandMark';
import type { InstallerState } from './useInstaller';

export function OperationStageView({
  state: s,
  completionTitle,
  showFeedbackDetails,
  autoUpdateRunning = false,
}: {
  state: InstallerState;
  completionTitle: string;
  showFeedbackDetails: boolean;
  autoUpdateRunning?: boolean;
}) {
  const isComplete = s.complete;
  const fillPercent = Math.max(0, Math.min(100, s.displayProgress));
  const percent = Math.round(fillPercent);
  const runningTitle = s.mode === 'uninstall'
    ? '正在卸载…'
    : s.mode === 'update'
      ? '正在更新…'
      : '正在安装…';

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
            <div className="progress-bar-row">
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
            <div
              className="progress-status"
              role={isComplete ? undefined : 'status'}
              aria-live={isComplete ? undefined : 'polite'}
            >
              <SpinnerIos16Regular className="progress-spinner" aria-hidden="true" />
              <span
                id={isComplete ? undefined : 'operation-message'}
                className="progress-message"
                title={s.feedback.message}
              >
                {s.feedback.message}
              </span>
            </div>
          </div>
        </div>

        {isComplete && showFeedbackDetails && (
          <div className="feedback-details stage-feedback-details">
            <MessageBar intent={s.feedback.intent === 'error' ? 'error' : 'warning'}>
              <MessageBarBody>{s.feedback.message}</MessageBarBody>
            </MessageBar>
          </div>
        )}
      </div>
    </section>
  );
}
