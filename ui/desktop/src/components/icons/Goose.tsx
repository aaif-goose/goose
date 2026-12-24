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
        d="M19.55 3.85C19.61 4.01 19.63 4.16 19.64 4.32C19.65 4.41 19.63 4.50 19.66 4.58C19.67 4.63 19.69 4.66 19.72 4.69C19.93 4.88 20.09 4.63 20.19 4.47C20.42 4.08 20.56 3.69 20.48 3.24C20.16 3.40 19.85 3.65 19.55 3.85ZM10.55 13.60C10.56 13.65 10.58 13.68 10.56 13.73C10.52 13.86 10.11 14.15 9.99 14.25C9.49 14.66 8.94 15.01 8.41 15.37C8.24 15.49 8.05 15.65 7.87 15.73C7.71 15.79 7.64 15.75 7.49 15.80C7.24 15.87 7.07 16.13 7.11 16.39C7.18 16.90 7.84 16.91 8.22 17.05C8.45 17.13 8.67 17.25 8.89 17.35C9.29 17.53 9.68 17.70 10.08 17.87C10.23 17.93 10.88 18.17 10.95 18.24C11.20 18.46 11.19 19.32 11.21 19.65C11.23 20.39 11.25 21.12 11.27 21.86C11.27 22.08 11.33 22.61 11.24 22.80C11.17 22.97 10.85 23.22 10.72 23.38C10.99 23.43 11.30 23.40 11.57 23.40C12.12 23.40 12.67 23.40 13.21 23.40C13.49 23.40 13.76 23.40 14.03 23.40C14.13 23.40 14.25 23.42 14.34 23.40C14.35 23.40 14.37 23.41 14.38 23.40C14.39 23.39 14.39 23.37 14.40 23.37C13.90 23.15 13.37 23.00 12.85 22.82C12.69 22.77 12.47 22.73 12.32 22.64C12.21 22.57 11.83 22.20 11.79 22.08C11.74 21.95 11.82 20.44 11.83 20.18C11.83 19.96 11.82 18.98 11.89 18.85C11.92 18.80 11.95 18.79 11.98 18.76C12.03 18.76 12.06 18.74 12.11 18.75C12.21 18.77 13.24 19.25 13.28 19.31C13.35 19.42 13.29 19.56 13.31 19.69C13.34 19.83 13.57 20.38 13.65 20.53C13.75 20.72 13.89 20.89 14.01 21.07C14.21 21.36 14.41 21.66 14.62 21.95C14.63 21.94 14.65 21.95 14.66 21.94C14.66 21.92 14.65 21.91 14.65 21.89C14.66 21.81 14.43 20.22 14.39 20.10C14.35 19.97 13.94 19.14 13.87 19.06C13.85 19.04 13.82 19.04 13.79 19.02C13.36 18.75 12.87 18.54 12.41 18.32C12.31 18.27 12.14 18.22 12.07 18.13C11.96 17.99 11.89 17.32 11.90 17.12C11.91 16.38 11.91 15.62 11.96 14.88C11.97 14.72 12.02 13.95 12.07 13.85C12.17 13.67 12.53 13.52 12.69 13.38C12.81 13.28 12.86 13.15 12.94 13.09C13.04 13.00 13.20 12.96 13.32 12.89C13.57 12.75 13.81 12.59 14.03 12.40C14.20 12.25 14.37 12.09 14.51 11.90C14.64 11.73 14.73 11.47 14.92 11.36C15.03 11.30 15.18 11.30 15.30 11.27C15.47 11.23 15.63 11.17 15.79 11.11C16.47 10.84 17.07 10.34 17.43 9.70C18.24 8.28 17.49 7.02 16.52 5.94C15.98 5.34 15.30 4.76 15.29 3.89C15.29 3.41 15.45 2.94 15.77 2.58C15.85 2.50 15.93 2.40 16.04 2.36C16.33 2.26 16.54 2.57 16.82 2.64C16.90 2.66 16.99 2.66 17.08 2.68C17.27 2.72 17.46 2.78 17.66 2.81C18.37 2.91 18.90 2.94 19.40 3.52C19.71 3.30 20.06 3.10 20.34 2.85C20.13 2.41 19.82 2.06 19.42 1.79C19.30 1.71 19.16 1.65 19.05 1.57C18.97 1.51 18.91 1.42 18.84 1.36C18.56 1.12 18.18 0.88 17.83 0.79C17.65 0.74 17.49 0.75 17.31 0.78C17.23 0.79 17.15 0.83 17.06 0.84C16.96 0.84 16.86 0.80 16.76 0.79C16.53 0.76 16.30 0.77 16.08 0.83C15.03 1.11 14.31 2.26 14.12 3.27C13.90 4.40 14.31 5.31 15.03 6.16C15.36 6.54 15.71 6.90 16.00 7.32C16.47 8.02 16.63 8.68 15.82 9.21C15.55 9.39 14.96 9.51 14.66 9.33C14.57 9.27 14.50 9.16 14.42 9.08C14.25 8.91 14.05 8.77 13.83 8.65C13.25 8.34 12.57 8.22 11.91 8.24C10.16 8.30 8.86 9.23 7.48 10.19C6.94 10.57 6.38 10.92 5.87 11.34C6.26 11.32 6.65 11.31 7.04 11.37C8.21 11.54 9.31 12.05 10.52 11.80C11.08 11.68 11.61 11.41 12.04 11.02C12.14 10.92 12.66 10.30 12.70 10.28C12.72 10.27 12.75 10.29 12.78 10.29C12.77 10.32 12.78 10.34 12.77 10.37C12.71 10.56 12.47 10.90 12.35 11.07C12.19 11.30 12.00 11.54 11.77 11.71C10.97 12.31 9.81 12.35 8.86 12.18C8.23 12.07 7.61 11.86 6.97 11.76C6.75 11.73 5.62 11.63 5.46 11.71C5.30 11.79 5.13 12.14 5.21 12.31C5.34 12.61 6.26 12.73 6.56 12.79C7.51 12.97 8.43 13.27 9.38 13.41C9.55 13.44 10.39 13.49 10.46 13.52C10.51 13.54 10.51 13.57 10.55 13.60ZM18.06 1.58C18.03 1.92 17.51 1.88 17.54 1.54C17.57 1.20 18.09 1.25 18.06 1.58ZM8.51 16.30C8.52 16.26 8.52 16.23 8.55 16.18C8.62 16.09 8.97 15.90 9.09 15.83C9.58 15.51 10.05 15.18 10.53 14.86C10.65 14.79 10.80 14.64 10.93 14.60C10.99 14.59 11.01 14.60 11.06 14.60C11.10 14.63 11.13 14.64 11.16 14.69C11.22 14.80 11.18 15.15 11.17 15.29C11.17 15.82 11.16 16.36 11.16 16.89C11.16 17.04 11.20 17.37 11.14 17.50C11.11 17.55 11.08 17.56 11.05 17.59C11.00 17.60 10.98 17.61 10.92 17.60C10.78 17.58 10.62 17.46 10.49 17.40C10.01 17.17 9.53 16.94 9.05 16.69C8.85 16.59 8.60 16.51 8.51 16.30Z"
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
