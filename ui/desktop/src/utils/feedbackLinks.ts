const NEW_ISSUE_URL = 'https://github.com/flowleap-ai/patbeam/issues/new';

const PUBLIC_PAGE_WARNING = `⚠️ **This page is public.** Do not write client names, matter details or text from unpublished applications. Do not attach the diagnostics report: it contains your full chat.`;

function newIssueUrl(template: string, label: string, body: string): string {
  const params = new URLSearchParams({
    template,
    labels: label,
    body: `${PUBLIC_PAGE_WARNING}\n\n---\n\n${body}`,
  });
  return `${NEW_ISSUE_URL}?${params.toString()}`;
}

export interface BugReportSystem {
  os: string;
  version: string;
  extensions: string;
  model: string;
}

export function reportBugUrl(system?: BugReportSystem): string {
  return newIssueUrl(
    'bug_report.md',
    'bug',
    `**What is wrong?**


**What did you do before it?**
1.
2.

**What did you expect?**


**Your system**
- **OS & Arch:** ${system?.os ?? ''}
- **PatBeam version:** ${system?.version ?? ''}
- **Extensions enabled:** ${system?.extensions ?? ''}
- **Provider & Model:** ${system?.model ?? ''}
`
  );
}

export function requestFeatureUrl(): string {
  return newIssueUrl(
    'feature_request.md',
    'enhancement',
    `**What do you want to do?**


**How do you do it now?**


**What must PatBeam do?**

`
  );
}
