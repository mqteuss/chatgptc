import { useId } from "react";

export const CLOUD_SILHOUETTE_PATH =
  "M 41.86 4 C 42.8 4, 45.52 3.94, 47.18 4.17 C 48.84 4.39, 50.22 4.72, 51.83 5.33 C 53.43 5.94, 55.37 6.91, 56.81 7.82 C 58.25 8.73, 59.3 10.42, 60.46 10.81 C 61.62 11.2, 62.62 10.28, 63.78 10.14 C 64.95 10.01, 66.05 9.9, 67.44 9.98 C 68.82 10.06, 70.81 10.37, 72.09 10.64 C 73.36 10.92, 73.8 11.06, 75.08 11.64 C 76.35 12.22, 78.23 13.08, 79.73 14.13 C 81.22 15.18, 82.88 16.7, 84.04 17.95 C 85.21 19.19, 85.84 20, 86.7 21.6 C 87.56 23.21, 88.69 26.14, 89.19 27.58 C 89.69 29.02, 89.58 29.08, 89.69 30.24 C 89.8 31.4, 89.97 33.06, 89.86 34.56 C 89.74 36.05, 88.58 37.66, 89.03 39.21 C 89.47 40.76, 91.63 42.47, 92.51 43.86 C 93.4 45.24, 93.84 46.24, 94.34 47.51 C 94.84 48.78, 95.25 49.78, 95.5 51.49 C 95.75 53.21, 95.83 56.31, 95.83 57.81 C 95.83 59.3, 95.75 59.35, 95.5 60.46 C 95.25 61.57, 94.84 63.17, 94.34 64.45 C 93.84 65.72, 93.4 66.74, 92.51 68.1 C 91.63 69.46, 90.1 71.42, 89.03 72.58 C 87.95 73.75, 87.03 74.36, 86.04 75.08 C 85.04 75.8, 84.26 76.32, 83.05 76.9 C 81.83 77.48, 79.75 77.57, 78.73 78.56 C 77.71 79.56, 77.71 81.39, 76.9 82.88 C 76.1 84.38, 75.02 86.17, 73.91 87.53 C 72.81 88.89, 71.37 90.1, 70.26 91.02 C 69.15 91.93, 68.77 92.29, 67.27 93.01 C 65.78 93.73, 62.9 94.87, 61.29 95.34 C 59.69 95.81, 59.08 95.78, 57.64 95.83 C 56.2 95.89, 54.43 95.94, 52.66 95.67 C 50.89 95.39, 48.62 94.78, 47.01 94.17 C 45.41 93.56, 44.3 92.87, 43.03 92.01 C 41.75 91.16, 40.48 89.41, 39.37 89.03 C 38.26 88.64, 37.49 89.55, 36.38 89.69 C 35.28 89.83, 34.39 89.99, 32.73 89.86 C 31.07 89.72, 27.91 89.19, 26.42 88.86 C 24.92 88.53, 24.7 88.31, 23.76 87.86 C 22.82 87.42, 21.66 86.76, 20.77 86.2 C 19.89 85.65, 19.33 85.32, 18.45 84.54 C 17.56 83.77, 16.29 82.49, 15.46 81.55 C 14.63 80.61, 14.24 80.33, 13.47 78.9 C 12.69 77.46, 11.39 74.74, 10.81 72.92 C 10.23 71.09, 10.09 69.48, 9.98 67.94 C 9.87 66.39, 10.01 64.84, 10.14 63.62 C 10.28 62.4, 11.36 62.01, 10.81 60.63 C 10.26 59.24, 7.68 56.59, 6.82 55.31 C 5.97 54.04, 6.1 54.26, 5.66 52.99 C 5.22 51.72, 4.42 49.78, 4.17 47.68 C 3.92 45.57, 3.94 42.42, 4.17 40.37 C 4.39 38.32, 4.83 37.05, 5.49 35.39 C 6.16 33.73, 6.99 32.01, 8.15 30.4 C 9.31 28.8, 11.14 26.94, 12.47 25.75 C 13.8 24.56, 14.63 24.07, 16.12 23.26 C 17.62 22.46, 20.41 21.77, 21.44 20.94 C 22.46 20.11, 21.88 19.22, 22.27 18.28 C 22.65 17.34, 23.15 16.29, 23.76 15.29 C 24.37 14.3, 25.06 13.3, 25.92 12.3 C 26.78 11.31, 27.86 10.2, 28.91 9.31 C 29.96 8.43, 31.23 7.6, 32.23 6.99 C 33.23 6.38, 33.84 6.08, 34.89 5.66 C 35.94 5.25, 37.43 4.75, 38.54 4.5 C 39.65 4.25, 40.98 4.25, 41.53 4.17 C 42.08 4.08, 40.92 4, 41.86 4 Z";

export function BrandLogoMark({
  size = 24,
  shimmer = false,
}: {
  size?: number;
  shimmer?: boolean;
}) {
  const rawId = useId().replace(/[:]/g, "");
  const cutoutMaskId = `cg-cloud-cutout-${rawId}`;
  const gradId = `cg-cloud-grad-${rawId}`;

  return (
    <svg width={size} height={size} viewBox="0 0 100 100" fill="none">
      <defs>
        <mask
          id={cutoutMaskId}
          maskUnits="userSpaceOnUse"
          x="0"
          y="0"
          width="100"
          height="100"
        >
          <path d={CLOUD_SILHOUETTE_PATH} fill="#ffffff" />
          <path
            d="M 28.8 37.2 L 36.8 50.1 L 28.8 63.0"
            stroke="#000000"
            strokeWidth="6.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            fill="none"
          />
          <line
            x1="52.6"
            y1="63.0"
            x2="71.2"
            y2="63.0"
            stroke="#000000"
            strokeWidth="6.4"
            strokeLinecap="round"
          />
        </mask>
        {shimmer && (
          <linearGradient
            id={gradId}
            gradientUnits="userSpaceOnUse"
            x1="-90"
            y1="-20"
            x2="90"
            y2="120"
          >
            <stop offset="0%" stopColor="currentColor" stopOpacity="0.46" />
            <stop offset="36%" stopColor="currentColor" stopOpacity="0.56" />
            <stop offset="50%" stopColor="currentColor" stopOpacity="1" />
            <stop offset="64%" stopColor="currentColor" stopOpacity="0.56" />
            <stop offset="100%" stopColor="currentColor" stopOpacity="0.46" />
            <animateTransform
              attributeName="gradientTransform"
              type="translate"
              from="-150 -45"
              to="240 45"
              begin="0.75s"
              dur="1.9s"
              repeatCount="indefinite"
            />
          </linearGradient>
        )}
      </defs>

      <rect
        x="0"
        y="0"
        width="100"
        height="100"
        mask={`url(#${cutoutMaskId})`}
        fill={shimmer ? `url(#${gradId})` : "currentColor"}
      />
    </svg>
  );
}

/**
 * Unified splash lockup: Cloud + >_ icon and "ChatGPT Code" wordmark share
 * the exact same root 1:1 coordinate space and a single <linearGradient>
 * (gradientUnits="userSpaceOnUse"), producing one fluid, relaxed continuous
 * shimmer wave across the icon and the full name without any dark left-edge mask.
 */
export function SplashBrandLockup() {
  const uid = useId().replace(/:/g, "");
  const cloudMaskId = `splash-cloud-mask-${uid}`;
  const revealClipId = `splash-wordmark-clip-${uid}`;
  const gradId = `splash-unified-shimmer-${uid}`;

  return (
    <div className="app-splash__logo app-splash__logo--unified">
      <svg
        className="app-splash__unified-svg"
        viewBox="0 0 500 124"
        width="334"
        height="83"
        role="img"
        aria-label="ChatGPT Code"
      >
        <defs>
          <mask
            id={cloudMaskId}
            maskUnits="userSpaceOnUse"
            x="0"
            y="0"
            width="500"
            height="124"
          >
            <rect x="0" y="0" width="500" height="124" fill="#000000" />
            <g transform="translate(54, 12)">
              <path d={CLOUD_SILHOUETTE_PATH} fill="#ffffff" />
              <path
                d="M 28.8 37.2 L 36.8 50.1 L 28.8 63.0"
                stroke="#000000"
                strokeWidth="6.4"
                strokeLinecap="round"
                strokeLinejoin="round"
                fill="none"
              />
              <line
                x1="52.6"
                y1="63.0"
                x2="71.2"
                y2="63.0"
                stroke="#000000"
                strokeWidth="6.4"
                strokeLinecap="round"
              />
            </g>
          </mask>

          <clipPath id={revealClipId}>
            <rect
              className="app-splash__clip-rect"
              x="0"
              y="0"
              width="346"
              height="124"
            />
          </clipPath>

          <linearGradient
            id={gradId}
            gradientUnits="userSpaceOnUse"
            x1="0"
            y1="8"
            x2="220"
            y2="86"
          >
            <stop offset="0%" stopColor="#cacad2" stopOpacity="0.82" />
            <stop offset="30%" stopColor="#e4e4ea" stopOpacity="0.90" />
            <stop offset="50%" stopColor="#ffffff" stopOpacity="1" />
            <stop offset="70%" stopColor="#e4e4ea" stopOpacity="0.90" />
            <stop offset="100%" stopColor="#cacad2" stopOpacity="0.82" />
            <animateTransform
              attributeName="gradientTransform"
              type="translate"
              values="-250 0; 540 0; 540 0"
              keyTimes="0; 0.72; 1"
              keySplines="0.4 0 0.2 1; 0 0 1 1"
              calcMode="spline"
              dur="3.6s"
              begin="0s"
              repeatCount="indefinite"
            />
          </linearGradient>
        </defs>

        <g clipPath={`url(#${revealClipId})`}>
          <g className="app-splash__wordmark app-splash__wordmark-slide">
            <text
              x="172"
              y="76"
              className="app-splash__svg-text"
              fill={`url(#${gradId})`}
            >
              <tspan className="app-splash__title">ChatGPT</tspan>{" "}
              <tspan dx="5" className="app-splash__suffix">Code</tspan>
            </text>
          </g>
        </g>

        <g className="app-splash__logo-glide">
          <rect
            x="54"
            y="12"
            width="100"
            height="100"
            mask={`url(#${cloudMaskId})`}
            fill={`url(#${gradId})`}
          />
        </g>
      </svg>
    </div>
  );
}
