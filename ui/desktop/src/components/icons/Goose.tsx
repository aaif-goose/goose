import { cn } from '../../utils';

export function Goose({ className = '' }) {
  return (
    <svg
      className={cn('text-flamingo', className)}
      width="24"
      height="24"
      viewBox="0 0 24 24"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
    >
      <path
        fillRule="evenodd"
        clipRule="evenodd"
        d="M21.26 3.71C21.23 3.71 21.20 3.70 21.17 3.71C21.04 3.76 20.29 4.32 20.15 4.43C20.20 4.62 20.23 4.81 20.24 5.00C20.25 5.14 20.22 5.32 20.26 5.45C20.28 5.51 20.30 5.56 20.35 5.59C20.60 5.77 20.77 5.42 20.87 5.25C21.15 4.80 21.44 4.23 21.26 3.71ZM19.94 3.99C20.22 3.86 20.91 3.40 21.09 3.19C20.86 2.65 20.45 2.22 19.97 1.90C19.83 1.80 19.65 1.73 19.51 1.62C19.42 1.55 19.35 1.45 19.26 1.37C18.93 1.07 18.47 0.79 18.03 0.67C17.81 0.61 17.60 0.62 17.38 0.66C17.27 0.68 17.18 0.73 17.07 0.73C16.96 0.73 16.84 0.68 16.72 0.67C16.44 0.63 16.16 0.65 15.89 0.72C14.62 1.05 13.69 2.50 13.47 3.73C13.22 5.12 13.72 6.23 14.61 7.27C15.01 7.74 15.45 8.19 15.80 8.71C16.19 9.29 16.49 9.90 16.03 10.54C15.90 10.73 15.72 10.90 15.52 11.03C15.22 11.21 14.46 11.35 14.15 11.15C14.04 11.09 13.96 10.95 13.88 10.86C13.71 10.69 13.52 10.55 13.32 10.42C12.82 10.11 12.24 9.93 11.65 9.85C9.14 9.52 7.30 10.84 5.36 12.18C4.87 12.52 4.38 12.85 3.90 13.20C3.78 13.29 3.60 13.38 3.51 13.49C3.49 13.52 3.49 13.55 3.48 13.57C3.50 13.58 3.52 13.61 3.54 13.62C3.63 13.64 4.15 13.61 4.30 13.61C4.57 13.63 4.83 13.66 5.09 13.71C6.71 14.03 8.25 14.67 9.88 13.93C10.35 13.72 10.77 13.40 11.13 13.02C11.23 12.91 11.67 12.35 11.73 12.31C11.76 12.29 11.78 12.31 11.81 12.30C11.81 12.33 11.84 12.35 11.84 12.38C11.83 12.51 11.16 13.45 11.04 13.60C10.64 14.06 10.13 14.35 9.55 14.52C7.80 15.05 6.47 14.39 4.79 14.11C4.50 14.06 3.10 13.94 2.88 14.04C2.77 14.10 2.55 14.43 2.53 14.55C2.42 15.13 3.67 15.28 4.08 15.35C4.54 15.44 5.01 15.53 5.47 15.65C6.31 15.85 7.13 16.08 7.99 16.19C8.24 16.22 8.49 16.24 8.74 16.25C8.89 16.26 9.09 16.23 9.23 16.28C9.31 16.31 9.39 16.36 9.44 16.43C9.55 16.59 9.52 16.82 9.53 17.00C9.54 17.38 9.55 17.77 9.57 18.15C9.57 18.29 9.61 18.46 9.57 18.60C9.54 18.69 9.50 18.76 9.43 18.82C9.12 19.09 7.93 19.01 8.10 19.66C8.30 20.42 9.28 19.37 9.57 20.05C9.66 20.24 9.60 20.54 9.60 20.75C9.60 21.17 9.60 21.58 9.60 22.00C9.60 22.15 9.63 22.34 9.60 22.49C9.54 22.74 9.33 22.92 9.47 23.20C9.53 23.31 9.62 23.38 9.73 23.43C9.90 23.50 10.12 23.48 10.30 23.49C10.81 23.52 11.31 23.56 11.81 23.53C12.03 23.52 12.38 23.58 12.50 23.34C12.65 23.04 12.37 22.92 12.15 22.86C11.91 22.79 11.66 22.72 11.41 22.67C11.24 22.64 11.05 22.66 10.89 22.60C10.81 22.58 10.75 22.55 10.69 22.50C10.52 22.32 10.58 22.00 10.58 21.77C10.58 21.43 10.53 19.69 10.61 19.51C10.72 19.23 11.33 19.10 11.60 18.98C12.24 18.70 12.84 18.34 13.42 17.95C13.55 17.87 13.72 17.79 13.82 17.67C13.94 17.53 13.99 17.36 13.93 17.18C13.86 16.95 13.24 16.23 13.06 16.00C12.99 15.90 12.87 15.79 12.83 15.67C12.80 15.55 12.81 15.44 12.87 15.33C12.96 15.16 13.20 15.05 13.34 14.93C13.52 14.77 13.69 14.61 13.85 14.43C14.00 14.25 14.28 13.74 14.42 13.64C14.57 13.55 14.81 13.54 14.98 13.50C15.22 13.44 15.46 13.36 15.69 13.25C16.80 12.75 17.75 11.73 17.93 10.50C18.15 8.95 17.10 7.72 16.13 6.66C15.47 5.95 14.84 5.29 14.92 4.24C14.95 3.92 15.04 3.59 15.19 3.31C15.31 3.08 15.64 2.61 15.91 2.55C16.16 2.50 16.27 2.69 16.45 2.80C16.55 2.87 16.66 2.91 16.78 2.94C16.89 2.97 17.01 2.96 17.13 2.99C17.36 3.04 17.58 3.11 17.82 3.15C18.41 3.24 19.01 3.26 19.52 3.61C19.68 3.72 19.81 3.86 19.94 3.99ZM18.31 1.65C18.27 2.05 17.66 2.02 17.66 1.61C17.67 1.18 18.35 1.22 18.31 1.65ZM10.68 16.41C10.72 16.15 10.93 16.08 11.16 16.03C11.27 16.01 11.36 15.97 11.47 16.00C11.53 16.01 11.58 16.03 11.63 16.07C11.74 16.15 12.42 16.88 12.47 16.99C12.51 17.08 12.54 17.16 12.52 17.25C12.51 17.35 12.46 17.41 12.40 17.48C12.26 17.64 11.28 18.21 11.08 18.23C10.96 18.24 10.84 18.21 10.75 18.12C10.68 18.06 10.65 17.98 10.63 17.89C10.60 17.75 10.65 16.59 10.68 16.41Z"
        fill="currentColor"
      />
    </svg>
  );
}

export function Rain({ className = '' }) {
  return (
    <svg
      width="103"
      height="103"
      viewBox="0 0 103 103"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      className={className}
    >
      <g id="wind">
        <g id="1" className="animate-[wind_2s_linear_infinite]">
          <path
            id="Vector 42_2"
            d="M66 33L62 37"
            stroke="url(#paint10_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 41_2"
            d="M70 43L68 45"
            stroke="url(#paint11_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 51_2"
            d="M60 34L59 35"
            stroke="url(#paint12_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 43_2"
            d="M56 47L52 51"
            stroke="url(#paint13_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 46_2"
            d="M98 1L94 5"
            stroke="url(#paint14_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 47_2"
            d="M102 11L100 13"
            stroke="url(#paint15_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 48_2"
            d="M88 15L84 19"
            stroke="url(#paint16_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 45_2"
            d="M76 26L72 30"
            stroke="url(#paint17_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 49_2"
            d="M87 28L83 32"
            stroke="url(#paint18_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 50_2"
            d="M76 34L74 36"
            stroke="url(#paint19_linear_2096_5587)"
            strokeLinecap="round"
          />
        </g>
        <g id="2" className="animate-[wind_2s_linear_1s_infinite]">
          <path
            id="Vector 42"
            d="M66 33L62 37"
            stroke="url(#paint0_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 41"
            d="M70 43L68 45"
            stroke="url(#paint1_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 51"
            d="M60 34L59 35"
            stroke="url(#paint2_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 43"
            d="M56 47L52 51"
            stroke="url(#paint3_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 46"
            d="M98 1L94 5"
            stroke="url(#paint4_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 47"
            d="M102 11L100 13"
            stroke="url(#paint5_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 48"
            d="M88 15L84 19"
            stroke="url(#paint6_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 45"
            d="M76 26L72 30"
            stroke="url(#paint7_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 49"
            d="M87 28L83 32"
            stroke="url(#paint8_linear_2096_5587)"
            strokeLinecap="round"
          />
          <path
            id="Vector 50"
            d="M76 34L74 36"
            stroke="url(#paint9_linear_2096_5587)"
            strokeLinecap="round"
          />
        </g>
      </g>
      <defs>
        <linearGradient
          id="paint0_linear_2096_5587"
          x1="64"
          y1="32.9437"
          x2="64"
          y2="37.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint1_linear_2096_5587"
          x1="69"
          y1="42.9719"
          x2="69"
          y2="45.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint2_linear_2096_5587"
          x1="59.5"
          y1="33.9859"
          x2="59.5"
          y2="35.0141"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint3_linear_2096_5587"
          x1="54"
          y1="46.9437"
          x2="54"
          y2="51.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint4_linear_2096_5587"
          x1="96"
          y1="0.943728"
          x2="96"
          y2="5.05625"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint5_linear_2096_5587"
          x1="101"
          y1="10.9719"
          x2="101"
          y2="13.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint6_linear_2096_5587"
          x1="86"
          y1="14.9437"
          x2="86"
          y2="19.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint7_linear_2096_5587"
          x1="74"
          y1="25.9437"
          x2="74"
          y2="30.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint8_linear_2096_5587"
          x1="85"
          y1="27.9437"
          x2="85"
          y2="32.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint9_linear_2096_5587"
          x1="75"
          y1="33.9719"
          x2="75"
          y2="36.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint10_linear_2096_5587"
          x1="64"
          y1="32.9437"
          x2="64"
          y2="37.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint11_linear_2096_5587"
          x1="69"
          y1="42.9719"
          x2="69"
          y2="45.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint12_linear_2096_5587"
          x1="59.5"
          y1="33.9859"
          x2="59.5"
          y2="35.0141"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint13_linear_2096_5587"
          x1="54"
          y1="46.9437"
          x2="54"
          y2="51.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint14_linear_2096_5587"
          x1="96"
          y1="0.943728"
          x2="96"
          y2="5.05625"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint15_linear_2096_5587"
          x1="101"
          y1="10.9719"
          x2="101"
          y2="13.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint16_linear_2096_5587"
          x1="86"
          y1="14.9437"
          x2="86"
          y2="19.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint17_linear_2096_5587"
          x1="74"
          y1="25.9437"
          x2="74"
          y2="30.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint18_linear_2096_5587"
          x1="85"
          y1="27.9437"
          x2="85"
          y2="32.0563"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
        <linearGradient
          id="paint19_linear_2096_5587"
          x1="75"
          y1="33.9719"
          x2="75"
          y2="36.0281"
          gradientUnits="userSpaceOnUse"
        >
          <stop stopColor="#EC5D2A" />
          <stop offset="1" stopColor="#57B9AF" />
        </linearGradient>
      </defs>
    </svg>
  );
}
