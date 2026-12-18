import React from "react";

interface IconProps {
  size?: number;
  strokeWidth?: number;
  className?: string;
}

/** 方案 A · TravelPerk 清新青柠方块 KM✦ 品牌图标（#C0FF50 衬 #151611 几何双字标 + 四角清新星标） */
export const BrandIcon: React.FC<IconProps> = ({ size = 20, className }) => (
  <svg
    className={className ? `ico ${className}` : "ico"}
    width={size}
    height={size}
    viewBox="0 0 40 40"
    fill="none"
    aria-label="KMLink"
  >
    <rect width="40" height="40" rx="11" fill="#C0FF50" />
    <path
      d="M8.5 14V30M15.4 14.5L9.4 22L15.7 29.5"
      stroke="#151611"
      strokeWidth="3.1"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <path
      d="M18.6 29.5V15.5L22.6 23.3L26.6 15.5V29.5"
      stroke="#151611"
      strokeWidth="3.0"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <path
      d="M31.2 4.8C31.9 8.2 32.8 9.1 36.2 9.8C32.8 10.5 31.9 11.4 31.2 14.8C30.5 11.4 29.6 10.5 26.2 9.8C29.6 9.1 30.5 8.2 31.2 4.8Z"
      fill="#151611"
    />
  </svg>
);

interface WordmarkProps {
  height?: number;
  color?: string;
  className?: string;
}

/** 方案 A · 几何利落 KMLink✦ 品牌字标（配四角清新星标） */
export const BrandWordmark: React.FC<WordmarkProps> = ({
  height = 17,
  color = "currentColor",
  className,
}) => {
  const width = Math.round(height * 3.16);
  return (
    <svg
      className={className ? `ico ${className}` : "ico"}
      width={width}
      height={height}
      viewBox="0 0 114 36"
      fill="none"
      aria-label="KMLink"
      style={{ display: "block", flexShrink: 0 }}
    >
      <text
        x="0"
        y="27.5"
        fill={color}
        fontFamily="var(--font-ui)"
        fontWeight="800"
        fontSize="27"
        letterSpacing="-0.9"
      >
        KMLink
      </text>
      <path
        d="M103 2.5C104 7.8 105.4 9.2 110.7 10.2C105.4 11.2 104 12.6 103 17.9C102 12.6 100.6 11.2 95.3 10.2C100.6 9.2 102 7.8 103 2.5Z"
        fill={color}
      />
    </svg>
  );
};

/** 通用页青柠品牌主卡专用 · 粗黑线双屏无缝跨屏简笔插画 */
export const DualScreenBridgeIllustration: React.FC<{ className?: string }> = ({ className }) => (
  <svg
    className={className}
    width={166}
    height={94}
    viewBox="0 0 166 94"
    fill="none"
    aria-hidden="true"
  >
    {/* TravelPerk 4-point fresh sparkles */}
    <path
      d="M84 6.5C84.9 11.1 86.1 12.3 90.7 13.2C86.1 14.1 84.9 15.3 84 19.9C83.1 15.3 81.9 14.1 77.3 13.2C81.9 12.3 83.1 11.1 84 6.5Z"
      fill="#151611"
    />
    <path
      d="M158.5 7.5C159 9.9 159.6 10.5 162 11C159.6 11.5 159 12.1 158.5 14.5C158 12.1 157.4 11.5 155 11C157.4 10.5 158 9.9 158.5 7.5Z"
      fill="#151611"
    />
    <circle cx="11" cy="70" r="2.2" fill="#151611" />

    {/* Left Screen (Peer Display) */}
    <rect x="8" y="26" width="56" height="40" rx="8" fill="#FFFFFF" stroke="#151611" strokeWidth="2.5" />
    <rect x="15" y="34" width="22" height="5" rx="2.5" fill="#7FDCF7" />
    <rect x="15" y="43" width="32" height="4" rx="2" fill="#ECE8DC" />
    <rect x="15" y="50" width="20" height="4" rx="2" fill="#ECE8DC" />
    <path d="M27 66L24 76H48L45 66" fill="#FFFFFF" stroke="#151611" strokeWidth="2.4" strokeLinejoin="round" />
    <line x1="19" y1="76" x2="53" y2="76" stroke="#151611" strokeWidth="2.5" strokeLinecap="round" />

    {/* Right Screen (Primary Monitor) */}
    <rect x="92" y="16" width="64" height="48" rx="9" fill="#FFFFFF" stroke="#151611" strokeWidth="2.5" />
    <rect x="100" y="24" width="18" height="6" rx="3" fill="#FD8A5F" />
    <rect x="122" y="24" width="12" height="6" rx="3" fill="#F0B4ED" />
    <rect x="138" y="24" width="10" height="6" rx="3" fill="#C8A0FC" />
    <rect x="100" y="36" width="46" height="19" rx="4.5" fill="#F6F3EA" stroke="#151611" strokeWidth="1.6" />
    <path d="M116 64L113 76H135L132 64" fill="#FFFFFF" stroke="#151611" strokeWidth="2.4" strokeLinejoin="round" />
    <line x1="106" y1="76" x2="142" y2="76" stroke="#151611" strokeWidth="2.5" strokeLinecap="round" />

    {/* Swooping Cursor Bridge */}
    <path
      d="M46 53C63 53 68 38 97 38"
      stroke="#151611"
      strokeWidth="2.4"
      strokeLinecap="round"
      strokeDasharray="4.5 4.5"
    />
    <g transform="translate(74, 34) rotate(-8)">
      <path
        d="M2 2L16 11.5L9.5 13L7 19.5L2 2Z"
        fill="#FFFFFF"
        stroke="#151611"
        strokeWidth="2.4"
        strokeLinejoin="round"
      />
    </g>
  </svg>
);

/* ═════════ Unified Rounded-Stroke Icon Set ═════════ */

const base = (size: number, sw: number, cls?: string) => ({
  className: cls ? `ico ${cls}` : "ico",
  width: size,
  height: size,
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: sw,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  "aria-hidden": true as const,
});

export const SpaceIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="2.5" y="5.5" width="8.5" height="11" rx="2" />
    <rect x="13" y="4" width="8.5" height="14" rx="2" />
    <line x1="12" y1="7.5" x2="12" y2="16.5" strokeDasharray="1.5 1.8" />
  </svg>
);

export const ShareIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="3.5" y="5" width="17" height="14" rx="2.5" />
    <line x1="8.5" y1="10" x2="15.5" y2="10" />
    <line x1="8.5" y1="14" x2="13.5" y2="14" />
  </svg>
);

export const ConnIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M10 13.5a3.5 3.5 0 0 0 5 .4l2.3-2.3a3.5 3.5 0 0 0-5-5l-1.3 1.3" />
    <path d="M14 10.5a3.5 3.5 0 0 0-5-.4L6.7 12.4a3.5 3.5 0 0 0 5 5l1.3-1.2" />
  </svg>
);

export const GearIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <circle cx="12" cy="12" r="3" />
    <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
  </svg>
);

export const LogIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="3.5" y="4.5" width="17" height="15" rx="2.5" />
    <polyline points="7.5 9.5 10.5 12 7.5 14.5" />
    <line x1="12.5" y1="14.5" x2="16.5" y2="14.5" />
  </svg>
);

export const MouseIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.85, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="6.5" y="3.2" width="11" height="17.6" rx="5.5" />
    <line x1="12" y1="7.2" x2="12" y2="10.8" />
  </svg>
);

export const KbdIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.85, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="3" y="6" width="18" height="12" rx="2.5" />
    <line x1="7" y1="10" x2="7.01" y2="10" />
    <line x1="10.3" y1="10" x2="10.31" y2="10" />
    <line x1="13.7" y1="10" x2="13.71" y2="10" />
    <line x1="17" y1="10" x2="17.01" y2="10" />
    <line x1="8" y1="14" x2="16" y2="14" />
  </svg>
);

export const AudioIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.85, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polygon points="11 5.5 6.5 9.2 3.5 9.2 3.5 14.8 6.5 14.8 11 18.5 11 5.5" />
    <path d="M15.2 8.8a4.8 4.8 0 0 1 0 6.4" />
    <path d="M18.2 6.2a8.4 8.4 0 0 1 0 11.6" />
  </svg>
);

export const ClipIcon: React.FC<IconProps> = ({ size = 15, strokeWidth = 1.85, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="8.2" y="3.2" width="7.6" height="3.2" rx="1" />
    <path d="M8.2 5H6.2a1.8 1.8 0 0 0-1.8 1.8v12.4A1.8 1.8 0 0 0 6.2 21h11.6a1.8 1.8 0 0 0 1.8-1.8V6.8A1.8 1.8 0 0 0 17.8 5h-2" />
    <line x1="8.5" y1="11.5" x2="15.5" y2="11.5" />
    <line x1="8.5" y1="15.5" x2="13.5" y2="15.5" />
  </svg>
);

export const CrossArrowsIcon: React.FC<IconProps> = ({ size = 10, strokeWidth = 2.2, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polyline points="7 8 3 12 7 16" />
    <polyline points="17 8 21 12 17 16" />
    <line x1="3" y1="12" x2="21" y2="12" />
  </svg>
);

export const PauseIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 2.1, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <line x1="9" y1="6.5" x2="9" y2="17.5" />
    <line x1="15" y1="6.5" x2="15" y2="17.5" />
  </svg>
);

export const PlayIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.6, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polygon points="7.5 5.5 18 12 7.5 18.5 7.5 5.5" fill="currentColor" />
  </svg>
);

export const UsbIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 1.8, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <circle cx="12" cy="18.5" r="2" />
    <line x1="12" y1="16.5" x2="12" y2="4.5" />
    <polyline points="9.5 7 12 4.5 14.5 7" />
    <path d="M12 13.5l-4-2.5V8.5" />
    <circle cx="8" cy="8" r="1.2" />
    <path d="M12 12l4-2.5V8" />
    <rect x="14.8" y="6" width="2.4" height="2.4" rx="0.4" />
  </svg>
);

export const ShieldIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M12 3.2l7 3v5.4c0 4.5-3 7.8-7 9.2-4-1.4-7-4.7-7-9.2V6.2l7-3z" />
    <polyline points="9.2 12.2 11.2 14.2 15.2 10" />
  </svg>
);

export const CopyIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 1.75, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="9" y="9" width="11" height="11" rx="2" />
    <path d="M5 15H4.5A1.5 1.5 0 0 1 3 13.5v-9A1.5 1.5 0 0 1 4.5 3h9A1.5 1.5 0 0 1 15 4.5V5" />
  </svg>
);

export const CheckIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 2.1, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polyline points="5.5 12.5 10 17 18.5 7.5" />
  </svg>
);

export const RefreshIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 1.85, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M20 5.5v4.5h-4.5" />
    <path d="M18.6 14.6A7.2 7.2 0 1 1 19 9.5" />
  </svg>
);

export const PencilIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.7, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M16.8 3.8a1.9 1.9 0 0 1 2.7 2.7L7.8 18.2 4 19.2l1-3.8z" />
  </svg>
);

export const MinusIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <line x1="6" y1="12" x2="18" y2="12" />
  </svg>
);

export const PlusIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <line x1="12" y1="6" x2="12" y2="18" />
    <line x1="6" y1="12" x2="18" y2="12" />
  </svg>
);

export const PowerIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 1.8, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M17.5 6.8a7.4 7.4 0 1 1-11 0" />
    <line x1="12" y1="3.5" x2="12" y2="11.5" />
  </svg>
);

export const ChevronRightIcon: React.FC<IconProps> = ({ size = 12, strokeWidth = 2.0, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polyline points="9.5 6.5 15 12 9.5 17.5" />
  </svg>
);

export const ChevronDownIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 2.0, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polyline points="6.5 9.5 12 15 17.5 9.5" />
  </svg>
);

export const EyeOffIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M17.9 17.9A10.1 10.1 0 0 1 12 19.8c-6.4 0-9.6-7.8-9.6-7.8a18.2 18.2 0 0 1 4.9-5.8" />
    <path d="M9.9 4.5A9.4 9.4 0 0 1 12 4.2c6.4 0 9.6 7.8 9.6 7.8a18.4 18.4 0 0 1-2.1 3.1" />
    <path d="M14.1 14.1a3 3 0 0 1-4.2-4.2" />
    <line x1="3" y1="3" x2="21" y2="21" />
  </svg>
);

export const WinMinIcon: React.FC<IconProps> = ({ size = 12, strokeWidth = 1.5, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <line x1="6" y1="12" x2="18" y2="12" />
  </svg>
);

export const WinCloseIcon: React.FC<IconProps> = ({ size = 12, strokeWidth = 1.5, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <line x1="7" y1="7" x2="17" y2="17" />
    <line x1="17" y1="7" x2="7" y2="17" />
  </svg>
);

export const RotateIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <path d="M20 7.5A8.5 8.5 0 1 0 18.6 16.5" />
    <polyline points="20 3.5 20 8 15.5 8" />
  </svg>
);

export const CalibrateIcon: React.FC<IconProps> = ({ size = 13, strokeWidth = 1.8, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="2.5" y="5.5" width="7.5" height="13" rx="1.6" />
    <rect x="14" y="7" width="7.5" height="11.5" rx="1.6" />
    <line x1="1.5" y1="12" x2="22.5" y2="12" strokeDasharray="2.2 2" />
  </svg>
);

export const LockIcon: React.FC<IconProps> = ({ size = 10, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <rect x="5" y="11" width="14" height="9.5" rx="2" />
    <path d="M8.5 11V7.8a3.5 3.5 0 0 1 7 0V11" />
  </svg>
);

export const UndoIcon: React.FC<IconProps> = ({ size = 11, strokeWidth = 1.9, className }) => (
  <svg {...base(size, strokeWidth, className)}>
    <polyline points="8.5 6.5 4 10.5 8.5 14.5" />
    <path d="M4.5 10.5H15a4.5 4.5 0 0 1 0 9H11" />
  </svg>
);

export const OrientRectIcon: React.FC<{ deg: number; size?: number }> = ({ deg, size = 13 }) => {
  const portrait = deg === 90 || deg === 270;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      className="ico"
      aria-hidden="true"
    >
      {portrait ? (
        <rect x="6.5" y="3" width="11" height="18" rx="2" />
      ) : (
        <rect x="3" y="6.5" width="18" height="11" rx="2" />
      )}
      {deg === 0 && <line x1="7" y1="9.2" x2="17" y2="9.2" strokeWidth={2.2} />}
      {deg === 180 && <line x1="7" y1="14.8" x2="17" y2="14.8" strokeWidth={2.2} />}
      {deg === 90 && <line x1="14.8" y1="7" x2="14.8" y2="17" strokeWidth={2.2} />}
      {deg === 270 && <line x1="9.2" y1="7" x2="9.2" y2="17" strokeWidth={2.2} />}
    </svg>
  );
};
