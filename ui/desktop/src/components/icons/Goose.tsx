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
        d="M19.57 3.87C19.60 3.99 19.62 4.12 19.64 4.25C19.65 4.36 19.62 4.49 19.66 4.59C19.67 4.63 19.70 4.67 19.73 4.70C19.94 4.87 20.09 4.62 20.19 4.47C20.36 4.18 20.62 3.66 20.49 3.32C20.48 3.30 20.46 3.28 20.45 3.26C20.15 3.41 19.82 3.64 19.57 3.87ZM10.56 13.64C10.56 13.69 10.57 13.72 10.55 13.77C10.49 13.88 10.08 14.17 9.96 14.27C9.49 14.66 8.98 14.99 8.48 15.32C8.30 15.45 8.11 15.61 7.90 15.71C7.87 15.72 7.84 15.76 7.79 15.77C7.72 15.79 7.65 15.77 7.58 15.78C7.33 15.82 7.13 16.00 7.10 16.26C7.05 16.84 7.74 16.90 8.13 17.04C8.42 17.14 8.69 17.29 8.96 17.42C9.37 17.62 9.79 17.81 10.21 17.99C10.37 18.06 10.95 18.27 11.03 18.38C11.19 18.58 11.16 19.47 11.16 19.74C11.17 20.39 11.17 21.04 11.17 21.69C11.17 21.81 11.21 22.10 11.18 22.21C11.12 22.36 11.05 22.33 11.02 22.40C10.95 22.55 10.84 23.24 10.86 23.41C11.20 23.50 11.76 23.44 12.14 23.44C12.65 23.44 13.24 23.49 13.74 23.42C13.80 23.33 13.91 23.20 13.93 23.09C13.94 23.06 13.93 23.03 13.93 23.01C13.50 22.77 12.95 22.63 12.48 22.46C12.28 22.39 12.05 22.33 11.89 22.20C11.85 21.92 11.88 21.62 11.88 21.34C11.88 20.82 11.88 20.30 11.89 19.78C11.89 19.60 11.85 19.11 11.89 18.96C11.91 18.91 11.93 18.90 11.96 18.86C12.01 18.84 12.03 18.82 12.08 18.82C12.18 18.83 13.05 19.23 13.10 19.29C13.19 19.43 13.11 19.88 13.17 20.06C13.22 20.22 13.79 21.12 13.91 21.27C14.14 21.23 14.43 21.14 14.63 21.01C14.60 20.82 13.99 19.02 13.92 18.93C13.88 18.89 13.80 18.89 13.76 18.87C13.72 18.85 13.69 18.81 13.66 18.79C13.39 18.64 12.16 18.19 12.05 18.05C11.91 17.87 11.90 17.22 11.90 16.99C11.92 16.13 11.91 15.26 12.01 14.40C12.02 14.26 12.01 14.06 12.06 13.93C12.07 13.88 12.07 13.85 12.10 13.81C12.20 13.66 12.61 13.48 12.76 13.33C12.83 13.26 12.87 13.15 12.94 13.09C13.01 13.02 13.13 12.99 13.21 12.95C13.36 12.87 13.51 12.78 13.66 12.69C13.98 12.47 14.27 12.21 14.51 11.90C14.63 11.74 14.72 11.49 14.89 11.38C15.01 11.30 15.59 11.19 15.80 11.11C16.48 10.84 17.08 10.34 17.44 9.70C18.24 8.27 17.49 7.02 16.52 5.94C15.99 5.35 15.32 4.77 15.29 3.92C15.28 3.43 15.45 2.94 15.78 2.58C15.86 2.49 15.93 2.40 16.05 2.36C16.33 2.27 16.54 2.57 16.83 2.64C16.91 2.66 17.00 2.66 17.08 2.68C17.28 2.72 17.47 2.78 17.67 2.81C18.35 2.91 18.90 2.94 19.38 3.50C19.65 3.39 20.11 3.05 20.33 2.85C20.15 2.41 19.81 2.05 19.42 1.79C19.30 1.71 19.16 1.65 19.05 1.57C18.97 1.51 18.91 1.42 18.83 1.35C18.56 1.11 18.18 0.87 17.82 0.79C17.45 0.69 17.36 0.83 17.06 0.84C16.96 0.84 16.86 0.80 16.76 0.79C16.52 0.75 16.27 0.77 16.04 0.84C15.01 1.14 14.30 2.27 14.12 3.27C13.91 4.40 14.31 5.32 15.03 6.16C15.36 6.55 15.72 6.90 16.00 7.32C16.47 8.03 16.63 8.68 15.82 9.22C15.54 9.40 14.95 9.51 14.66 9.33C14.56 9.27 14.50 9.16 14.42 9.08C14.27 8.93 14.09 8.80 13.90 8.69C13.40 8.40 12.82 8.27 12.25 8.24C10.38 8.17 9.01 9.13 7.55 10.15C7.22 10.38 6.88 10.60 6.55 10.83C6.36 10.97 6.14 11.11 5.98 11.28C6.00 11.29 6.01 11.32 6.04 11.33C6.13 11.36 6.40 11.32 6.51 11.33C6.77 11.33 7.03 11.36 7.28 11.41C8.60 11.67 9.85 12.19 11.17 11.59C11.56 11.41 11.92 11.15 12.22 10.84C12.30 10.75 12.64 10.32 12.69 10.29C12.72 10.27 12.74 10.29 12.77 10.28C12.77 10.31 12.78 10.33 12.77 10.36C12.74 10.51 12.43 10.96 12.33 11.10C12.17 11.32 11.99 11.54 11.78 11.70C10.98 12.31 9.82 12.35 8.87 12.19C8.23 12.07 7.61 11.86 6.97 11.76C6.75 11.73 5.63 11.63 5.47 11.71C5.31 11.79 5.13 12.14 5.20 12.31C5.32 12.57 6.00 12.68 6.26 12.73C6.68 12.82 7.11 12.89 7.53 12.99C8.15 13.14 8.75 13.32 9.38 13.41C9.54 13.44 10.40 13.49 10.46 13.52C10.52 13.55 10.53 13.59 10.56 13.64ZM18.06 1.58C18.03 1.92 17.51 1.88 17.54 1.54C17.57 1.20 18.09 1.25 18.06 1.58ZM8.53 16.30C8.54 16.25 8.53 16.22 8.56 16.18C8.64 16.06 8.94 15.92 9.07 15.84C9.54 15.53 10.00 15.21 10.47 14.90C10.59 14.82 10.82 14.63 10.95 14.60C11.00 14.58 11.03 14.60 11.08 14.61C11.11 14.64 11.14 14.65 11.16 14.70C11.22 14.83 11.18 15.16 11.17 15.30C11.17 15.82 11.16 16.34 11.16 16.87C11.16 17.02 11.20 17.29 11.15 17.43C11.14 17.48 11.11 17.49 11.08 17.53C11.04 17.55 11.01 17.57 10.96 17.56C10.83 17.56 10.57 17.39 10.45 17.34C10.16 17.20 8.72 16.56 8.58 16.41C8.55 16.37 8.55 16.34 8.53 16.30Z"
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
