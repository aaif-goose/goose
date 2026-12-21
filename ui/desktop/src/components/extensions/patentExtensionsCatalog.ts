import type { ExtensionFormData } from '../settings/extensions/utils';

export type PatentCatalogCategory = 'patent-data' | 'firm-docket' | 'documents' | 'research';

export interface PatentCatalogEntry {
  id: string;
  extensionName: string;
  title: string;
  category: PatentCatalogCategory;
  summary: string;
  badge: string;
  actionKind: 'patent-data-settings' | 'install-template';
  docsUrl?: string;
  template?: ExtensionFormData;
}

export const PATENT_CATALOG_CATEGORIES: Array<{ id: PatentCatalogCategory | 'all'; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'patent-data', label: 'Patent Data' },
  { id: 'firm-docket', label: 'Firm & Docket' },
  { id: 'documents', label: 'Documents & Cloud' },
  { id: 'research', label: 'Science & Research' },
];

export const PATENT_EXTENSIONS_CATALOG: PatentCatalogEntry[] = [
  {
    id: 'patbeam-patent-data',
    extensionName: 'patbeam-patent-data',
    title: 'PatBeam Patent Data (EPO · USPTO · OpenAlex)',
    category: 'patent-data',
    badge: 'Built-in · Zero Login',
    summary:
      'Direct-to-office EPO OPS, USPTO ODP, keyless OpenAlex NPL & arXiv, patent figures, examiner baseline, and local Word (.docx) / PDF craft tools.',
    actionKind: 'patent-data-settings',
  },
  {
    id: 'patleap-firm-docket',
    extensionName: 'patleap',
    title: 'PatLeap Firm Docket & Workspaces',
    category: 'firm-docket',
    badge: 'OAuth 2.1 · Firm Walls',
    summary:
      'Connect PatBeam to your firm’s PatLeap MCP server for docket lookups, matter/project workspaces, firm-shared EPO/USPTO keys, and per-attorney ethical walls.',
    actionKind: 'install-template',
    template: {
      name: 'patleap',
      description: 'PatLeap firm docket, matter workspaces, and shared patent office connectors.',
      type: 'streamable_http',
      endpoint: 'https://your-firm.patleap.com/mcp',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Replace the endpoint URL with your firm’s PatLeap /mcp URL (found on the Get PatBeam page in PatLeap). PatBeam will authenticate via OAuth 2.1.',
    },
  },
  {
    id: 'mistral-ocr',
    extensionName: 'patbeam-patent-data',
    title: 'Mistral OCR for Scanned Office Actions & Drawings',
    category: 'patent-data',
    badge: 'Optional Key',
    summary:
      'High-accuracy OCR for scanned foreign office actions, legacy patent PDFs, and multi-column prior art documents inside PatBeam Patent Data.',
    actionKind: 'patent-data-settings',
  },
  {
    id: 'dpma-connect-plus',
    extensionName: 'patbeam-patent-data',
    title: 'DPMAconnectPlus (German Patent Office)',
    category: 'patent-data',
    badge: 'Optional Key',
    summary:
      'Direct access to German Patent & Trade Mark Office (DE) patent and utility model registers and bibliographic records.',
    actionKind: 'patent-data-settings',
  },
  {
    id: 'microsoft-365',
    extensionName: 'microsoft-365',
    title: 'Microsoft 365 & SharePoint',
    category: 'documents',
    badge: 'Remote MCP',
    summary:
      'Read matter folders, Word drafts, and correspondence from your firm’s Microsoft 365 / SharePoint MCP gateway.',
    actionKind: 'install-template',
    template: {
      name: 'microsoft-365',
      description: 'Connect to Microsoft 365 / SharePoint via your firm MCP endpoint.',
      type: 'streamable_http',
      endpoint: 'https://',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Enter your organization’s Microsoft 365 / SharePoint MCP server URL and any required headers.',
    },
  },
  {
    id: 'google-drive',
    extensionName: 'google-drive',
    title: 'Google Drive & Docs',
    category: 'documents',
    badge: 'Local or Remote MCP',
    summary:
      'Access client invention disclosures, figures, and shared prosecution folders stored in Google Drive.',
    actionKind: 'install-template',
    template: {
      name: 'google-drive',
      description: 'Read and search client invention disclosures and folders in Google Drive.',
      type: 'stdio',
      cmd: 'npx -y @modelcontextprotocol/server-gdrive',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Requires Node.js (npx) and your Google Drive OAuth credentials JSON configured locally.',
    },
  },
  {
    id: 'darkline-pdf-tools',
    extensionName: 'darkline',
    title: 'Darkline — PDF tools: OCR, compare, redaction, forms',
    category: 'documents',
    badge: 'Local CLI · Optional',
    summary:
      'Optional local PDF engine for scanned-page OCR, visual PDF compare, verified redaction, office form filling, and filing-pair PDF checks. PatBeam works fully without it.',
    actionKind: 'install-template',
    docsUrl: 'https://github.com/anomalyco/darkline#install',
    template: {
      name: 'darkline',
      description: 'Local PDF tools confined to the open matter folder (OCR, compare, redaction, forms).',
      type: 'stdio',
      cmd: 'darkline mcp',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Darkline is optional and PatBeam never downloads any binary on its own. If darkline is already installed on this computer, save to enable it (confined to the open matter folder). If absent, install it first from Darkline’s official installer: https://github.com/anomalyco/darkline#install',
    },
  },
  {
    id: 'pubmed-biotech',
    extensionName: 'pubmed',
    title: 'PubMed & Biomedical Prior Art',
    category: 'research',
    badge: 'Life Sciences · Open',
    summary:
      'Search NIH PubMed biomedical literature and clinical publications for pharma, biotech, and medical-device prior art.',
    actionKind: 'install-template',
    template: {
      name: 'pubmed',
      description: 'Search NIH PubMed biomedical literature for life-sciences prior art.',
      type: 'streamable_http',
      endpoint: 'https://pubmed.mcp.claude.com/mcp',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Connects to a PubMed MCP endpoint for life-sciences prior art search. You can replace the URL with any self-hosted PubMed MCP server.',
    },
  },
  {
    id: 'flowleap-patstat',
    extensionName: 'flowleap-patstat',
    title: 'FlowLeap PATSTAT Landscape Analytics',
    category: 'patent-data',
    badge: 'Analytics · Optional',
    summary:
      'Portfolio-scale EPO PATSTAT filing trends, CPC/IPC landscapes, citation graphs, and assignee family analytics.',
    actionKind: 'install-template',
    template: {
      name: 'flowleap-patstat',
      description: 'Portfolio-scale EPO PATSTAT analytics and citation landscapes.',
      type: 'streamable_http',
      endpoint: 'https://mcp.flowleap.ai/mcp',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
      installation_notes:
        'Optional commercial analytics extension. Works alongside local PatBeam Patent Data.',
    },
  },
];
