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
          ~900 tok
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
            <td>pi, Cline v4, OpenHands, FreeHand, Aider</td>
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
              Gemini CLI, Hermes Agent, Roo Code, Codex CLI{' '}
              <span className={styles.mutedNote}>(local path)</span>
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
              <strong>
                OpenCode, Codex CLI <span className={styles.mutedNote}>(OpenAI/Azure)</span>, goose (oi-kit)
              </strong>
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

export function StrategyTable(): React.ReactElement {
  return (
    <div className={`${styles.scope} ${styles.tableWrap}`}>
      <table>
        <thead>
          <tr>
            <th>Strategy</th>
            <th>Best for</th>
            <th>Cache</th>
          </tr>
        </thead>
        <tbody>
          <tr className={styles.highlightRow}>
            <td className={styles.patternCell}>
              <strong>In-band (same-prefix)</strong>
              <div className={styles.patternSub}>
                <code>CompactionMode::InBand</code>
              </div>
            </td>
            <td>
              Default for frontier coding agents; compacts proactively on the live prefix before hitting the limit
            </td>
            <td>
              <span className={`${styles.badge} ${styles.badgeYes}`}>Yes</span>
            </td>
          </tr>
          <tr>
            <td className={styles.patternCell}>
              <strong>Standalone (fresh-prompt)</strong>
              <div className={styles.patternSub}>
                <code>CompactionMode::Standalone</code> / <code>summarize</code>
              </div>
            </td>
            <td>
              Separate cheaper summarizer models, overflow recovery, or fallback when an in-band reply is unusable
            </td>
            <td>
              <span className={`${styles.badge} ${styles.badgeNo}`}>No</span>
            </td>
          </tr>
          <tr>
            <td className={styles.patternCell}>
              <strong>Reactive provider wrapper</strong>
              <div className={styles.patternSub}>
                <code>CompactingProvider</code>
              </div>
            </td>
            <td>
              Simple apps without an agent loop; intercepts <code>ContextLengthExceeded</code>, compacts, and retries
              once
            </td>
            <td>
              <span className={`${styles.badge} ${styles.badgeNo}`}>No</span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

export function OiKitCallout(): React.ReactElement {
  return (
    <div className={`${styles.scope} ${styles.ctaBox}`}>
      <div className={styles.ctaTitle}>
        Build with <code>oi-kit</code>
      </div>
      <p>
        Context management is easier to evolve when it&apos;s a swappable step instead of hardcoded into your loop.
        Build on <code>oi-kit</code> - the same Rust runtime powering goose - to pick the compaction strategy that fits
        your agent, or plug in your own <code>Operation</code> alongside providers and tools.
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
