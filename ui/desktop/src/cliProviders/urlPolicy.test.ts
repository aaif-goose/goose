import { describe, expect, it } from 'vitest';
import {
  antigravityManifestTarget,
  buildCliEnvironment,
  compareSemver,
  detectClaudeInstallSource,
  extractSemver,
  isNewerVersion,
  parseClaudeAuthStatusJson,
  parsePypiSimpleLatestVersion,
  validateSignInUrl,
} from './urlPolicy';

describe('validateSignInUrl', () => {
  it('accepts official HTTPS sign-in hosts for each provider', () => {
    expect(validateSignInUrl('claude-acp', 'https://claude.ai/oauth/authorize?code=123')).toBe(
      'https://claude.ai/oauth/authorize?code=123'
    );
    expect(validateSignInUrl('claude-acp', 'https://console.anthropic.com/login')).toBe(
      'https://console.anthropic.com/login'
    );
    expect(
      validateSignInUrl('antigravity-acp', 'https://accounts.google.com/o/oauth2/v2/auth')
    ).toBe('https://accounts.google.com/o/oauth2/v2/auth');
    expect(validateSignInUrl('vibe-acp', 'https://console.mistral.ai/auth/cli')).toBe(
      'https://console.mistral.ai/auth/cli'
    );
  });

  it('rejects non-HTTPS, credentialed, whitespace, and lookalike domains', () => {
    expect(validateSignInUrl('claude-acp', 'http://claude.ai/oauth')).toBeNull();
    expect(validateSignInUrl('claude-acp', 'https://user:pass@claude.ai/oauth')).toBeNull();
    expect(validateSignInUrl('claude-acp', 'https://claude.ai.evil.example/oauth')).toBeNull();
    expect(validateSignInUrl('claude-acp', 'https://notclaude.ai/oauth')).toBeNull();
    expect(validateSignInUrl('antigravity-acp', 'https://claude.ai/oauth')).toBeNull();
    expect(validateSignInUrl('vibe-acp', 'javascript:alert(1)')).toBeNull();
    expect(validateSignInUrl('vibe-acp', 'https://mistral.ai/a b')).toBeNull();
  });
});

describe('semver and update helpers', () => {
  it('extracts and compares semver strings', () => {
    expect(extractSemver('2.1.12 (Claude Code)')).toBe('2.1.12');
    expect(extractSemver('v1.6.4')).toBe('1.6.4');
    expect(compareSemver('1.10.0', '1.9.9')).toBeGreaterThan(0);
    expect(isNewerVersion('1.6.4', '1.6.5')).toBe(true);
    expect(isNewerVersion('1.6.5', '1.6.5')).toBe(false);
    expect(isNewerVersion('1.6.5', '1.6.4')).toBe(false);
  });

  it('parses PyPI simple JSON and ignores yanked and prerelease versions', () => {
    const latest = parsePypiSimpleLatestVersion({
      versions: ['1.0.0', '1.2.0', '1.3.0', '1.4.0-rc1'],
      files: [
        { filename: 'mistral_vibe-1.0.0-py3-none-any.whl', yanked: false },
        { filename: 'mistral_vibe-1.2.0-py3-none-any.whl', yanked: false },
        { filename: 'mistral_vibe-1.3.0-py3-none-any.whl', yanked: true },
        { filename: 'mistral_vibe-1.4.0-rc1-py3-none-any.whl', yanked: false },
      ],
    });
    expect(latest).toBe('1.2.0');
  });

  it('detects native vs package-manager Claude installs', () => {
    expect(detectClaudeInstallSource('/Users/a/.local/share/claude/versions/2.1.12')).toBe(
      'native'
    );
    expect(detectClaudeInstallSource('C:\\Users\\a\\.local\\bin\\claude.exe')).toBe('native');
    expect(detectClaudeInstallSource('/opt/homebrew/Cellar/claude/1.0.0/bin/claude')).toBe(
      'package_manager'
    );
    expect(
      detectClaudeInstallSource('/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js')
    ).toBe('package_manager');
  });

  it('builds Antigravity manifest target names', () => {
    expect(antigravityManifestTarget('darwin', 'arm64')).toBe('darwin_arm64');
    expect(antigravityManifestTarget('darwin', 'x64')).toBe('darwin_amd64');
    expect(antigravityManifestTarget('win32', 'x64')).toBe('windows_amd64');
    expect(antigravityManifestTarget('freebsd', 'x64')).toBeNull();
  });
});

describe('parseClaudeAuthStatusJson', () => {
  it('parses signed-in JSON with email and subscription type', () => {
    expect(
      parseClaudeAuthStatusJson(
        JSON.stringify({
          loggedIn: true,
          email: 'attorney@firm.eu',
          subscriptionType: 'max',
        })
      )
    ).toEqual({
      loggedIn: true,
      accountLabel: 'attorney@firm.eu (max)',
    });
  });

  it('returns null for malformed JSON', () => {
    expect(parseClaudeAuthStatusJson('not json')).toBeNull();
  });
});

describe('buildCliEnvironment', () => {
  it('prepends ~/.local/bin on posix without duplicating existing PATH entries', () => {
    const env = buildCliEnvironment({ PATH: '/usr/bin:/Users/me/.local/bin' }, 'darwin', '/Users/me');
    const parts = (env.PATH ?? '').split(':');
    expect(parts[0]).toBe('/Users/me/.local/bin');
    expect(parts.filter((p) => p === '/Users/me/.local/bin')).toHaveLength(1);
    expect(parts).toContain('/usr/bin');
  });
});
