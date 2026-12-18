import React, { useEffect, useRef, useState } from "react";

interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  ariaLabel: string;
}

export const ArchSwitch: React.FC<SwitchProps> = ({ checked, onChange, ariaLabel }) => (
  <button
    type="button"
    role="switch"
    aria-checked={checked}
    aria-label={ariaLabel}
    className={`arch-sw ${checked ? "on" : ""}`}
    onClick={() => onChange(!checked)}
  >
    <span className="knob" />
  </button>
);

interface SliderProps {
  min: number;
  max: number;
  step: number;
  value: number;
  tickAt?: number;
  format: (v: number) => string;
  onInput?: (v: number) => void;
  onCommit: (v: number) => void | Promise<unknown>;
  ariaLabel: string;
}

export const ArchSlider: React.FC<SliderProps> = ({
  min,
  max,
  step,
  value,
  tickAt,
  format,
  onInput,
  onCommit,
  ariaLabel,
}) => {
  const trackRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  const [liveVal, setLiveVal] = useState<number | null>(null);
  const [pendingVal, setPendingVal] = useState<number | null>(null);
  const commitSeq = useRef(0);

  useEffect(() => {
    if (!dragging && pendingVal !== null && Math.abs(value - pendingVal) < 1e-4) {
      setPendingVal(null);
    }
  }, [value, dragging, pendingVal]);

  const cur = liveVal ?? pendingVal ?? value;
  const frac = Math.min(1, Math.max(0, (cur - min) / (max - min)));
  const tickFrac = tickAt !== undefined ? Math.min(1, Math.max(0, (tickAt - min) / (max - min))) : null;

  const valueAtClientX = (clientX: number): number => {
    const el = trackRef.current;
    if (!el) return cur;
    const rect = el.getBoundingClientRect();
    const t = Math.min(1, Math.max(0, (clientX - rect.left) / Math.max(1, rect.width)));
    const raw = min + t * (max - min);
    const snapped = Math.round(raw / step) * step;
    return Math.min(max, Math.max(min, Number(snapped.toFixed(4))));
  };

  const commitValue = (v: number) => {
    const id = ++commitSeq.current;
    setPendingVal(v);
    Promise.resolve(onCommit(v)).finally(() => {
      if (commitSeq.current === id) {
        setPendingVal(null);
      }
    });
  };

  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // 合成事件下依赖 window 监听兜底
    }
    setDragging(true);
    const v = valueAtClientX(e.clientX);
    setLiveVal(v);
    onInput?.(v);
  };

  useEffect(() => {
    document.body.classList.toggle("is-grabbing", dragging);
    return () => {
      document.body.classList.remove("is-grabbing");
    };
  }, [dragging]);

  useEffect(() => {
    if (!dragging) return;
    const onMove = (e: PointerEvent) => {
      const v = valueAtClientX(e.clientX);
      setLiveVal(v);
      onInput?.(v);
    };
    const onUp = (e: PointerEvent) => {
      const v = valueAtClientX(e.clientX);
      setDragging(false);
      setLiveVal(null);
      commitValue(v);
    };
    const onCancel = () => {
      setDragging(false);
      setLiveVal(null);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
    };
  }, [dragging, min, max, step]);

  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "ArrowLeft" || e.key === "ArrowDown") {
      e.preventDefault();
      commitValue(Math.max(min, Number((cur - step).toFixed(4))));
    } else if (e.key === "ArrowRight" || e.key === "ArrowUp") {
      e.preventDefault();
      commitValue(Math.min(max, Number((cur + step).toFixed(4))));
    }
  };

  return (
    <div className="arch-slider">
      <div
        ref={trackRef}
        className="slider-hit"
        role="slider"
        tabIndex={0}
        aria-label={ariaLabel}
        aria-valuemin={min}
        aria-valuemax={max}
        aria-valuenow={cur}
        onPointerDown={onPointerDown}
        onKeyDown={onKeyDown}
      >
        <div className="slider-rail">
          <div className="slider-fill" style={{ width: `${frac * 100}%` }} />
        </div>
        {tickFrac !== null && <span className="slider-tick" style={{ left: `${tickFrac * 100}%` }} />}
        <div className={`slider-thumb ${dragging ? "dragging" : ""}`} style={{ left: `${frac * 100}%` }} />
      </div>
      <span className="slider-val">{format(cur)}</span>
    </div>
  );
};

export interface SegmentedOption<T extends string | number = number> {
  value: T;
  label: string;
  title?: string;
}

interface SegmentedProps<T extends string | number = number> {
  options: Array<SegmentedOption<T>>;
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
}

export function ArchSegmented<T extends string | number = number>({
  options,
  value,
  onChange,
  ariaLabel,
}: SegmentedProps<T>): React.ReactElement {
  const idx = Math.max(
    0,
    options.findIndex((o) => o.value === value)
  );
  const count = Math.max(1, options.length);
  return (
    <div className="arch-seg" role="radiogroup" aria-label={ariaLabel}>
      <div
        className="arch-seg-thumb"
        style={{
          width: `calc((100% - 6px) / ${count})`,
          transform: `translateX(${idx * 100}%)`,
        }}
      />
      {options.map((opt) => (
        <button
          key={String(opt.value)}
          type="button"
          role="radio"
          aria-checked={opt.value === value}
          title={opt.title}
          className={`arch-seg-btn ${opt.value === value ? "active" : ""}`}
          onClick={() => onChange(opt.value)}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

interface PillGroupProps<T extends string | number = string> {
  options: Array<SegmentedOption<T>>;
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
  compact?: boolean;
}

export function ArchPillGroup<T extends string | number = string>({
  options,
  value,
  onChange,
  ariaLabel,
  compact = false,
}: PillGroupProps<T>): React.ReactElement {
  return (
    <div className={`arch-pills ${compact ? "compact" : ""}`} role="radiogroup" aria-label={ariaLabel}>
      {options.map((opt) => (
        <button
          key={String(opt.value)}
          type="button"
          role="radio"
          aria-checked={opt.value === value}
          title={opt.title}
          className={`arch-pill-btn ${opt.value === value ? "active" : ""}`}
          onClick={() => onChange(opt.value)}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}
