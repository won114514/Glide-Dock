import { useEffect, useRef } from 'react';
import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Tab,
  TabList,
} from '@fluentui/react-components';
import legalDocs from 'virtual:legal-docs';
import type { LegalBlock, LegalDocument, LegalInlineRun } from 'virtual:legal-docs';

export type LegalTab = 'terms' | 'privacy' | 'licenses';

interface LegalDialogProps {
  open: boolean;
  tab: LegalTab;
  onTabChange: (tab: LegalTab) => void;
  onClose: () => void;
}

function InlineRuns({ runs }: { runs: LegalInlineRun[] }) {
  return (
    <>
      {runs.map((run, index) => {
        if (run.type === 'bold') {
          return <strong key={index}>{run.text}</strong>;
        }
        if (run.type === 'code') {
          return <code key={index} className="legal-code">{run.text}</code>;
        }
        return <span key={index}>{run.text}</span>;
      })}
    </>
  );
}

function LegalDocView({ doc }: { doc: LegalDocument }) {
  return (
    <div className="legal-doc">
      {doc.meta.length > 0 && (
        <div className="legal-meta-box">
          {doc.meta.map((lineRuns, index) => (
            <p key={index} className="legal-meta-line">
              <InlineRuns runs={lineRuns} />
            </p>
          ))}
        </div>
      )}
      {doc.blocks.map((block: LegalBlock, index: number) => {
        if (block.type === 'heading') {
          return block.level === 2 ? (
            <h3 key={index} className="legal-h2"><InlineRuns runs={block.runs} /></h3>
          ) : (
            <h4 key={index} className="legal-h3"><InlineRuns runs={block.runs} /></h4>
          );
        }
        if (block.type === 'paragraph') {
          return (
            <p key={index} className="legal-p">
              <InlineRuns runs={block.runs} />
            </p>
          );
        }
        if (block.type === 'table') {
          return (
            <div key={index} className="legal-table-wrap">
              <table className="legal-table">
                <thead>
                  <tr>
                    {block.headers.map((headerRuns, colIndex) => (
                      <th key={colIndex} scope="col"><InlineRuns runs={headerRuns} /></th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {block.rows.map((row, rowIndex) => (
                    <tr key={rowIndex}>
                      {row.map((cellRuns, colIndex) => (
                        <td key={colIndex}><InlineRuns runs={cellRuns} /></td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          );
        }
        const ListTag = block.type === 'ordered-list' ? 'ol' : 'ul';
        return (
          <ListTag key={index} className="legal-list">
            {block.items.map((item, itemIndex) => (
              <li key={itemIndex}>
                <InlineRuns runs={item.runs} />
                {item.subItems.length > 0 && (
                  <ul className="legal-sublist">
                    {item.subItems.map((sub, subIndex) => (
                      <li key={subIndex}><InlineRuns runs={sub} /></li>
                    ))}
                  </ul>
                )}
              </li>
            ))}
          </ListTag>
        );
      })}
    </div>
  );
}

function LicensesView() {
  return (
    <div className="legal-doc">
      <div className="legal-meta-box">
        <p className="legal-meta-line">
          <strong>主体开源许可</strong>：<code className="legal-code">MIT OR Apache-2.0</code>（您可任选其一遵守）。
        </p>
        <p className="legal-meta-line">
          <strong>可选云端字体库</strong>：<code className="legal-code">won114514/fonts</code> 托管的 19 款字体均遵循 <strong>SIL OFL 1.1</strong>，禁止单独打包售卖。
        </p>
        <p className="legal-meta-line">
          <strong>安装向导与第三方声明</strong>：完整依赖声明随程序安装在目录内，也可在安装后于「设置 → 关于 → 开源鸣谢」查看。
        </p>
      </div>

      <h3 className="legal-h2">MIT License</h3>
      <pre className="legal-license-pre"><code>{legalDocs.licenses.mit}</code></pre>

      <h3 className="legal-h2">Apache License 2.0</h3>
      <pre className="legal-license-pre"><code>{legalDocs.licenses.apache}</code></pre>
    </div>
  );
}

export function LegalDialog({ open, tab, onTabChange, onClose }: LegalDialogProps) {
  const scrollRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (open && scrollRef.current) {
      scrollRef.current.scrollTop = 0;
    }
  }, [open, tab]);

  const title =
    tab === 'terms'
      ? legalDocs.terms.title
      : tab === 'privacy'
        ? legalDocs.privacy.title
        : '开源许可说明（MIT / Apache-2.0）';

  return (
    <Dialog open={open} onOpenChange={(_, data) => { if (!data.open) onClose(); }}>
      <DialogSurface id="legal-dialog" className="legal-dialog-surface">
        <DialogBody className="legal-dialog-body">
          <DialogTitle className="legal-dialog-title">{title}</DialogTitle>
          <div className="legal-dialog-tabs">
            <TabList
              selectedValue={tab}
              onTabSelect={(_, data) => onTabChange(data.value as LegalTab)}
              size="small"
              appearance="subtle"
            >
              <Tab id="legal-tab-terms" value="terms">用户协议</Tab>
              <Tab id="legal-tab-privacy" value="privacy">隐私政策</Tab>
              <Tab id="legal-tab-licenses" value="licenses">开源许可</Tab>
            </TabList>
          </div>
          <DialogContent ref={scrollRef} className="legal-dialog-content">
            {tab === 'terms' ? (
              <LegalDocView doc={legalDocs.terms} />
            ) : tab === 'privacy' ? (
              <LegalDocView doc={legalDocs.privacy} />
            ) : (
              <LicensesView />
            )}
          </DialogContent>
          <DialogActions>
            <Button id="legal-dialog-close" appearance="primary" onClick={onClose}>
              关闭
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
