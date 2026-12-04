import React, { useEffect, useRef, useState } from "react";
import type { AppSnapshot } from "../types/kmlink";
import { copyText } from "../lib/api";
import { CheckIcon, CopyIcon } from "../lib/icons";

interface LogsPageProps {
  snap: AppSnapshot;
}

export const LogsPage: React.FC<LogsPageProps> = ({ snap }) => {
  const logs = snap.logs ?? [];
  const [copied, setCopied] = useState(false);
  const boxRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1300);
    return () => window.clearTimeout(t);
  }, [copied]);

  useEffect(() => {
    const el = boxRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [logs.length]);

  const handleCopyAll = async () => {
    const text = logs.map((entry) => `[${entry.timestamp}] ${entry.message}`).join("\n");
    const ok = await copyText(text, false);
    if (ok) setCopied(true);
  };

  return (
    <div className="page-body log-page">
      <div className="log-head">
        <span className="row-s">最近 {logs.length} 条运行记录</span>
        <button
          type="button"
          className={`ed-btn sm ${copied ? "copied" : ""}`}
          disabled={logs.length === 0}
          onClick={() => void handleCopyAll()}
        >
          {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
          <span>{copied ? "已复制" : "复制全部"}</span>
        </button>
      </div>

      <div ref={boxRef} className="log-box" role="log" aria-live="polite">
        {logs.length === 0 ? (
          <div className="log-empty">暂无运行记录</div>
        ) : (
          logs.map((entry) => (
            <div key={entry.id} className="log-line">
              <span className="log-ts">{entry.timestamp}</span>
              <span className="log-msg">{entry.message}</span>
            </div>
          ))
        )}
      </div>
    </div>
  );
};
