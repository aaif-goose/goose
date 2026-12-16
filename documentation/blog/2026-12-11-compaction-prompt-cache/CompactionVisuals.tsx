import React from 'react';
import Link from '@docusaurus/Link';
import styles from './CompactionVisuals.module.css';

const MONO = 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace';

export function PrefixWireDiagram(): React.ReactElement {
  return (
    <figure className={`${styles.scope} ${styles.figure}`}>
      <div className={styles.figureHeader}>
        <span className={styles.figureTitle}>What goes on the wire at token 0</span>
        <span className={styles.figureSub}>Prompt caches match strictly left to right</span>
      </div>
      <svg
        className={styles.figureSvg}
        viewBox="0 0 680 236"
        xmlns="http://www.w3.org/2000/svg"
        role="img"
        aria-label="Prompt prefix comparison between Turn N, fresh-prompt compaction, and same-prefix compaction"
      >
        <defs>
          <pattern
            id="compactionHatchMiss"
            width="8"
            height="8"
            patternUnits="userSpaceOnUse"
            patternTransform="rotate(45)"
          >
            <line
              x1="0"
              y1="0"
              x2="0"
              y2="8"
              stroke="var(--c-danger)"
              strokeOpacity="0.28"
              strokeWidth="2"
            />
          </pattern>
        </defs>

        <text x="0" y="16" fill="var(--c-text)" fontSize="12" fontWeight="600">
          Turn N (normal turn, warm cache)
        </text>
        <text
          x="680"
          y="16"
          textAnchor="end"
          fill="var(--c-text-muted)"
          fontSize="11.5"
          fontFamily={MONO}
        >
          224k tokens · 98% cached
        </text>

        <rect
          x="0"
          y="24"
          width="76"
          height="30"
          rx="5"
          fill="var(--c-accent-soft)"
          stroke="var(--c-accent-border)"
        />
        <text x="38" y="43" textAnchor="middle" fill="var(--c-accent)" fontSize="11.5" fontWeight="600">
          tools
        </text>

        <rect
          x="80"
          y="24"
          width="76"
          height="30"
          rx="5"
          fill="var(--c-accent-soft)"
          stroke="var(--c-accent-border)"
        />
        <text x="118" y="43" textAnchor="middle" fill="var(--c-accent)" fontSize="11.5" fontWeight="600">
          system
        </text>

        <rect
          x="160"
          y="24"
          width="380"
          height="30"
          rx="5"
          fill="var(--c-accent-soft)"
          stroke="var(--c-accent-border)"
        />
        <text x="350" y="43" textAnchor="middle" fill="var(--c-accent)" fontSize="11.5" fontWeight="600">
          conversation history (~220k tokens)
        </text>

        <rect
          x="544"
          y="24"
          width="72"
          height="30"
          rx="5"
          fill="var(--c-surface-2)"
          stroke="var(--c-border-strong)"
        />
        <text x="580" y="43" textAnchor="middle" fill="var(--c-text-muted)" fontSize="11">
          tool result
        </text>

        <text x="0" y="92" fill="var(--c-danger)" fontSize="12" fontWeight="600">
          Fresh-prompt compaction (misses at token 0)
        </text>
        <text
          x="680"
          y="92"
          textAnchor="end"
          fill="var(--c-danger)"
          fontSize="11.5"
          fontFamily={MONO}
        >
          178k tokens · 0% cached · $0.60
        </text>

        <line
          x1="2"
          y1="97"
          x2="2"
          y2="136"
          stroke="var(--c-danger)"
          strokeWidth="2"
          strokeDasharray="3 2"
        />

        <rect
          x="0"
          y="100"
          width="110"
          height="30"
          rx="5"
          fill="var(--c-danger-soft)"
          stroke="var(--c-danger-border)"
        />
        <rect x="0" y="100" width="110" height="30" rx="5" fill="url(#compactionHatchMiss)" />
        <text x="55" y="119" textAnchor="middle" fill="var(--c-danger)" fontSize="11" fontWeight="600">
          summary sys
        </text>

        <rect
          x="114"
          y="100"
          width="424"
          height="30"
          rx="5"
          fill="var(--c-danger-soft)"
          stroke="var(--c-danger-border)"
        />
        <rect x="114" y="100" width="424" height="30" rx="5" fill="url(#compactionHatchMiss)" />
        <text x="326" y="119" textAnchor="middle" fill="var(--c-danger)" fontSize="11.5" fontWeight="600">
          {'"<conversation>...flattened text...</conversation>" (full price)'}
        </text>

        <text x="0" y="170" fill="var(--c-ok)" fontSize="12" fontWeight="600">
          Same-prefix compaction (reuses the whole prefix)
        </text>
        <text
          x="680"
          y="170"
          textAnchor="end"
          fill="var(--c-ok)"
          fontSize="11.5"
          fontFamily={MONO}
        >
          230k tokens · 97% cached · $0.13
        </text>

        <rect
          x="0"
          y="178"
          width="76"
          height="30"
          rx="5"
          fill="var(--c-ok-soft)"
          stroke="var(--c-ok-border)"
        />
        <text x="38" y="197" textAnchor="middle" fill="var(--c-ok)" fontSize="11.5" fontWeight="600">
          tools
        </text>

        <rect
          x="80"
          y="178"
          width="76"
          height="30"
          rx="5"
          fill="var(--c-ok-soft)"
          stroke="var(--c-ok-border)"
        />
        <text x="118" y="197" textAnchor="middle" fill="var(--c-ok)" fontSize="11.5" fontWeight="600">
          system
        </text>

        <rect
          x="160"
          y="178"
          width="380"
          height="30"
          rx="5"
          fill="var(--c-ok-soft)"
          stroke="var(--c-ok-border)"
        />
        <text x="350" y="197" textAnchor="middle" fill="var(--c-ok)" fontSize="11.5" fontWeight="600">
          conversation history (~220k tokens)
        </text>

        <rect
          x="544"
          y="178"
          width="72"
          height="30"
          rx="5"
          fill="var(--c-ok-soft)"
          stroke="var(--c-ok-border)"
        />
        <text x="580" y="197" textAnchor="middle" fill="var(--c-ok)" fontSize="11" fontWeight="600">
          tool result
        </text>

        <rect
          x="620"
          y="178"
          width="60"
          height="30"
          rx="5"
          fill="var(--c-surface-2)"
          stroke="var(--c-border-strong)"
        />
        <text x="650" y="197" textAnchor="middle" fill="var(--c-text)" fontSize="11" fontWeight="600">
          prompt
        </text>

        <path d="M 1 214 L 1 219 L 615 219 L 615 214" fill="none" stroke="var(--c-ok)" strokeWidth="1.3" />
        <text x="308" y="232" textAnchor="middle" fill="var(--c-ok)" fontSize="11" fontWeight="600">
          exact byte-for-byte cache hit from Turn N
        </text>

        <path
          d="M 621 214 L 621 219 L 679 219 L 679 214"
          fill="none"
          stroke="var(--c-text-faint)"
          strokeWidth="1.3"
        />
        <text x="650" y="232" textAnchor="middle" fill="var(--c-text-faint)" fontSize="10.5">
          ~400 tok
        </text>
      </svg>
    </figure>
  );
}

export function StatStrip(): React.ReactElement {
  return (
    <div className={`${styles.scope} ${styles.statStrip}`}>
      <div className={styles.statCard}>
        <div className={styles.statLabel}>Median cost</div>
        <div className={`${styles.statValue} ${styles.statAccent}`}>4.6x less</div>
        <div className={styles.statSub}>$0.60 down to $0.13</div>
      </div>
      <div className={styles.statCard}>
        <div className={styles.statLabel}>Median cache hit</div>
        <div className={styles.statValue}>97.2%</div>
        <div className={styles.statSub}>up from 0.0%</div>
      </div>
      <div className={styles.statCard}>
        <div className={styles.statLabel}>Median TTFT</div>
        <div className={`${styles.statValue} ${styles.statOk}`}>28% faster</div>
        <div className={styles.statSub}>5.53s down to 3.98s</div>
      </div>
      <div className={styles.statCard}>
        <div className={styles.statLabel}>Median input size</div>
        <div className={styles.statValue}>+52k</div>
        <div className={styles.statSub}>230k vs 178k tokens</div>
      </div>
    </div>
  );
}

interface LatencyGroup {
  title: string;
  sub: string;
  note: string;
  coldMed: number;
  coldP90: number;
  warmMed: number;
  warmP90: number;
  showP90: boolean;
}

const LATENCY_GROUPS: LatencyGroup[] = [
  {
    title: 'Compaction turns',
    sub: 'gemini-4-neon (n=23)',
    note: '-28% median',
    coldMed: 5.53,
    coldP90: 7.5,
    warmMed: 3.98,
    warmP90: 10.02,
    showP90: false,
  },
  {
    title: 'Claude Opus 5.5',
    sub: '150k-250k tok (n=771)',
    note: '1.8x med · 3.0x p90',
    coldMed: 5.08,
    coldP90: 13.52,
    warmMed: 2.85,
    warmP90: 4.56,
    showP90: true,
  },
  {
    title: 'Gemini 4 Neon',
    sub: '100k-260k tok (n=2,087)',
    note: '1.4x med · 2.3x p90',
    coldMed: 6.39,
    coldP90: 24.83,
    warmMed: 4.46,
    warmP90: 10.6,
    showP90: true,
  },
];

export function LatencyChart(): React.ReactElement {
  const W = 680;
  const H = 248;
  const left = 158;
  const right = 135;
  const top = 26;
  const bottom = 24;
  const pw = W - left - right;
  const sx = (v: number) => left + (v / 26) * pw;

  return (
    <figure className={`${styles.scope} ${styles.figure}`}>
      <div className={styles.figureHeader}>
        <span className={styles.figureTitle}>Time to first token: cold prefill vs cached prefix</span>
        <span className={styles.figureSub}>Median (solid) and p90 (faint) TTFT from real gateway traces</span>
      </div>
      <svg
        className={styles.figureSvg}
        viewBox={`0 0 ${W} ${H}`}
        xmlns="http://www.w3.org/2000/svg"
        role="img"
        aria-label="Horizontal bar chart comparing median and p90 time to first token for uncached versus cached large-context requests"
      >
        <rect x={left} y="3" width="10" height="10" rx="2.5" fill="var(--c-danger)" fillOpacity="0.85" />
        <text x={left + 15} y="12" fill="var(--c-text-muted)" fontSize="11">
          Uncached / fresh-prompt
        </text>
        <rect x={left + 162} y="3" width="10" height="10" rx="2.5" fill="var(--c-ok)" fillOpacity="0.88" />
        <text x={left + 177} y="12" fill="var(--c-text-muted)" fontSize="11">
          Cached / same-prefix
        </text>
        <rect
          x={left + 308}
          y="3"
          width="16"
          height="10"
          rx="2.5"
          fill="var(--c-surface-2)"
          stroke="var(--c-border-strong)"
        />
        <text x={left + 329} y="12" fill="var(--c-text-faint)" fontSize="11">
          faint = p90
        </text>

        {[0, 5, 10, 15, 20, 25].map((v) => {
          const xx = sx(v);
          return (
            <g key={v}>
              <line x1={xx} y1={top} x2={xx} y2={H - bottom} stroke="var(--c-grid)" strokeWidth="1" />
              <text
                x={xx}
                y={H - 8}
                textAnchor="middle"
                fill="var(--c-text-faint)"
                fontSize="10.5"
                fontFamily={MONO}
              >
                {v}s
              </text>
            </g>
          );
        })}

        {LATENCY_GROUPS.map((g, idx) => {
          const gy = top + idx * 62 + 6;
          const y1 = gy + 5;
          const y2 = gy + 26;
          const coldEnd = sx(g.showP90 ? g.coldP90 : g.coldMed);
          const warmEnd = sx(g.showP90 ? g.warmP90 : g.warmMed);

          return (
            <g key={g.title}>
              {idx > 0 && (
                <line x1="0" y1={gy - 7} x2={W} y2={gy - 7} stroke="var(--c-border)" strokeWidth="1" />
              )}
              <text x="0" y={gy + 15} fill="var(--c-text)" fontSize="12" fontWeight="650">
                {g.title}
              </text>
              <text x="0" y={gy + 30} fill="var(--c-text-faint)" fontSize="10.5">
                {g.sub}
              </text>
              <text x="0" y={gy + 44} fill="var(--c-ok)" fontSize="10.5" fontWeight="600">
                {g.note}
              </text>

              {g.showP90 && (
                <rect
                  x={left}
                  y={y1}
                  width={Math.max(2, sx(g.coldP90) - left)}
                  height="15"
                  rx="4"
                  fill="var(--c-danger-soft)"
                  stroke="var(--c-danger-border)"
                  strokeWidth="1"
                />
              )}
              <rect
                x={left}
                y={y1}
                width={Math.max(2, sx(g.coldMed) - left)}
                height="15"
                rx="4"
                fill="var(--c-danger)"
                fillOpacity="0.85"
              />
              <text
                x={coldEnd + 7}
                y={y1 + 11.5}
                fill="var(--c-danger)"
                fontSize="10.5"
                fontFamily={MONO}
                fontWeight="600"
              >
                {g.showP90 ? `${g.coldMed.toFixed(2)}s (p90 ${g.coldP90.toFixed(1)}s)` : `${g.coldMed.toFixed(2)}s`}
              </text>

              {g.showP90 && (
                <rect
                  x={left}
                  y={y2}
                  width={Math.max(2, sx(g.warmP90) - left)}
                  height="15"
                  rx="4"
                  fill="var(--c-ok-soft)"
                  stroke="var(--c-ok-border)"
                  strokeWidth="1"
                />
              )}
              <rect
                x={left}
                y={y2}
                width={Math.max(2, sx(g.warmMed) - left)}
                height="15"
                rx="4"
                fill="var(--c-ok)"
                fillOpacity="0.88"
              />
              <text
                x={warmEnd + 7}
                y={y2 + 11.5}
                fill="var(--c-ok)"
                fontSize="10.5"
                fontFamily={MONO}
                fontWeight="600"
              >
                {g.showP90 ? `${g.warmMed.toFixed(2)}s (p90 ${g.warmP90.toFixed(1)}s)` : `${g.warmMed.toFixed(2)}s`}
              </text>
            </g>
          );
        })}
      </svg>
    </figure>
  );
}

export function HarnessTable(): React.ReactElement {
  return (
    <div className={`${styles.scope} ${styles.tableWrap}`}>
      <table>
        <thead>
          <tr>
            <th>Pattern</th>
            <th>Agents</th>
            <th>Cache</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <td className={styles.patternCell}>
              <strong>Flattened fresh prompt</strong>
              <div className={styles.patternSub}>Swaps system, drops tools</div>
            </td>
            <td>pi, Hermes Agent, Cline, Roo Code, OpenHands, FreeHand, Aider</td>
            <td>
              <span className={`${styles.badge} ${styles.badgeNo}`}>No</span>
            </td>
          </tr>
          <tr>
            <td className={styles.patternCell}>
              <strong>Structured, broken prefix</strong>
              <div className={styles.patternSub}>Swaps system or drops tools</div>
            </td>
            <td>
              Gemini CLI, Codex CLI <span className={styles.mutedNote}>(local path)</span>
            </td>
            <td>
              <span className={`${styles.badge} ${styles.badgeNo}`}>No</span>
            </td>
          </tr>
          <tr className={styles.highlightRow}>
            <td className={styles.patternCell}>
              <strong>Same-prefix turn</strong>
              <div className={styles.patternSub}>Keeps system, tools, history</div>
            </td>
            <td>
              <strong>OpenCode, goose (oi-kit)</strong>
            </td>
            <td>
              <span className={`${styles.badge} ${styles.badgeYes}`}>Yes</span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

const HARNESS_ROWS = [
  {
    name: 'goose',
    sub: '100% ctx · 98.8% hit',
    cached: true,
    inC: 0.0391,
    outC: 0.0835,
    note: '$0.123 ($0.04 in)',
  },
  {
    name: 'pi',
    sub: '79% ctx · 0% hit',
    cached: false,
    inC: 0.4869,
    outC: 0.0287,
    note: '$0.516 ($0.49 in)',
  },
];

export function HarnessCostChart(): React.ReactElement {
  const W = 680;
  const H = 156;
  const left = 160;
  const right = 148;
  const top = 30;
  const bottom = 26;
  const plotW = W - left - right;
  const sx = (v: number) => left + (v / 0.58) * plotW;

  return (
    <figure className={`${styles.scope} ${styles.figure}`}>
      <div className={styles.figureHeader}>
        <span className={styles.figureTitle}>
          Compaction cost: goose vs pi on <code>gemini-4-neon</code>
        </span>
        <span className={styles.figureSub}>Same ~210k-token Rust session · stacked input + output USD</span>
      </div>
      <svg
        className={styles.figureSvg}
        viewBox={`0 0 ${W} ${H}`}
        xmlns="http://www.w3.org/2000/svg"
        role="img"
        aria-label="Horizontal stacked bar chart comparing compaction input and output USD cost for goose ($0.123, $0.04 input) versus pi ($0.516, $0.49 input) on Gemini 4 Neon"
      >
        <rect x={left} y="6" width="10" height="10" rx="2.5" fill="var(--c-ok)" fillOpacity="0.88" />
        <text x={left + 15} y="15" fill="var(--c-text-muted)" fontSize="11">
          Input (cached)
        </text>
        <rect x={left + 108} y="6" width="10" height="10" rx="2.5" fill="var(--c-danger)" fillOpacity="0.85" />
        <text x={left + 123} y="15" fill="var(--c-text-muted)" fontSize="11">
          Input (uncached)
        </text>
        <rect
          x={left + 230}
          y="6"
          width="10"
          height="10"
          rx="2.5"
          fill="var(--c-text-faint)"
          fillOpacity="0.45"
        />
        <text x={left + 245} y="15" fill="var(--c-text-muted)" fontSize="11">
          Output + reasoning
        </text>

        {[0, 0.1, 0.2, 0.3, 0.4, 0.5].map((v) => {
          const xx = sx(v);
          return (
            <g key={v}>
              <line x1={xx} y1={top} x2={xx} y2={H - bottom} stroke="var(--c-grid)" strokeWidth="1" />
              <text
                x={xx}
                y={H - 8}
                textAnchor="middle"
                fill="var(--c-text-faint)"
                fontSize="10.5"
                fontFamily={MONO}
              >
                ${v.toFixed(2)}
              </text>
            </g>
          );
        })}

        {HARNESS_ROWS.map((r, idx) => {
          const y = top + idx * 46 + 6;
          const inW = Math.max(2, sx(r.inC) - left);
          const outW = Math.max(2, sx(r.inC + r.outC) - sx(r.inC));
          const endX = left + inW + 1.5 + outW;

          return (
            <g key={r.name}>
              <text
                x="0"
                y={y + 13}
                fill={r.cached ? 'var(--c-accent)' : 'var(--c-text)'}
                fontSize="12.5"
                fontWeight={r.cached ? '700' : '650'}
              >
                {r.name}
              </text>
              <text x="0" y={y + 27} fill="var(--c-text-faint)" fontSize="10.5">
                {r.sub}
              </text>
              <rect
                x={left}
                y={y + 4}
                width={inW}
                height="20"
                rx="3.5"
                fill={r.cached ? 'var(--c-ok)' : 'var(--c-danger)'}
                fillOpacity={r.cached ? '0.88' : '0.85'}
              />
              <rect
                x={left + inW + 1.5}
                y={y + 4}
                width={outW}
                height="20"
                rx="3.5"
                fill="var(--c-text-faint)"
                fillOpacity="0.42"
              />
              <text
                x={endX + 8}
                y={y + 18}
                fill={r.cached ? 'var(--c-ok)' : 'var(--c-danger)'}
                fontSize="11.5"
                fontFamily={MONO}
                fontWeight="650"
              >
                {r.note}
              </text>
            </g>
          );
        })}
      </svg>
      <figcaption className={styles.figureCaption}>
        <code>pi</code> pays 12x more on compaction input ($0.49 vs $0.04) and 4.2x more overall ($0.516 vs $0.123),
        even though it leaves the last 43k tokens uncompacted. Bars show warm-replica runs (Gemini implicit caching has
        no sticky routing; goose averaged $0.123 across two runs at 98.6% and 99.0% hit).
      </figcaption>
    </figure>
  );
}

export function OiKitCallout(): React.ReactElement {
  return (
    <div className={`${styles.scope} ${styles.ctaBox}`}>
      <div className={styles.ctaTitle}>
        Build with <code>oi-kit</code>
      </div>
      <p>
        Same-prefix compaction is the kind of detail that&apos;s easy to miss when rolling an agent loop from scratch.
        Build on <code>oi-kit</code> - the same Rust runtime powering goose - and you get it out of the box alongside
        providers, tools, and the unrolled agent loop.
      </p>
      <div className={styles.ctaLinks}>
        <Link className={styles.ctaPrimary} to="/docs/oi-kit/hello-world">
          Get started with oi-kit &rarr;
        </Link>
        <a
          className={styles.ctaSecondary}
          href="https://github.com/aaif-goose/goose/tree/main/crates/oi-kit-agent"
          target="_blank"
          rel="noreferrer"
        >
          Browse oi-kit-agent
        </a>
      </div>
    </div>
  );
}
