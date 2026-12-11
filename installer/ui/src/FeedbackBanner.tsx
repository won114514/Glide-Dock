import { Button, MessageBar, MessageBarActions, MessageBarBody } from '@fluentui/react-components';
import { Dismiss16Regular } from '@fluentui/react-icons';
import type { FeedbackIntent } from './useInstaller';

export function FeedbackBanner({
  message,
  intent,
  exiting,
  className = '',
  onDismiss,
  onPause,
  onResume,
}: {
  message: string;
  intent: FeedbackIntent;
  exiting: boolean;
  className?: string;
  onDismiss: () => void;
  onPause: () => void;
  onResume: () => void;
}) {
  return (
    <div
      className={`feedback-details${exiting ? ' is-exiting' : ''}${className ? ` ${className}` : ''}`}
      aria-hidden={exiting}
      onMouseEnter={onPause}
      onMouseLeave={onResume}
      onFocus={onPause}
      onBlur={onResume}
    >
      <div className="feedback-details-inner">
        <MessageBar intent={intent === 'error' ? 'error' : 'warning'}>
          <MessageBarBody>{message}</MessageBarBody>
          <MessageBarActions
            containerAction={
              <Button
                aria-label="关闭提示"
                appearance="transparent"
                icon={<Dismiss16Regular />}
                disabled={exiting}
                onClick={onDismiss}
              />
            }
          />
        </MessageBar>
      </div>
    </div>
  );
}
