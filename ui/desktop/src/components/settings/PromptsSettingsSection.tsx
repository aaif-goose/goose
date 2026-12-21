import { useState, useEffect, useCallback } from 'react';
import {
  acpGetPrompt,
  acpListPrompts,
  acpResetPrompt,
  acpSavePrompt,
  type PromptContent,
  type PromptTemplate,
} from '../../acp/prompts';
import { Card, CardContent, CardHeader, CardTitle } from '../ui/card';
import { Button } from '../ui/button';
import { AlertTriangle, ChevronDown, ChevronRight, RotateCcw, ArrowLeft, Scale } from 'lucide-react';
import { toast } from 'react-toastify';
import { defineMessages, useIntl } from '../../i18n';

const i18n = defineMessages({
  failedToLoadPrompts: {
    id: 'promptsSettings.failedToLoadPrompts',
    defaultMessage: 'Failed to load prompts',
  },
  failedToLoadPrompt: {
    id: 'promptsSettings.failedToLoadPrompt',
    defaultMessage: 'Failed to load prompt',
  },
  confirmResetAll: {
    id: 'promptsSettings.confirmResetAll',
    defaultMessage:
      'Are you sure you want to reset all prompts to their defaults? This cannot be undone.',
  },
  allPromptsReset: {
    id: 'promptsSettings.allPromptsReset',
    defaultMessage: 'All prompts reset to defaults',
  },
  failedToResetPrompts: {
    id: 'promptsSettings.failedToResetPrompts',
    defaultMessage: 'Failed to reset prompts',
  },
  promptSaved: {
    id: 'promptsSettings.promptSaved',
    defaultMessage: 'Prompt saved',
  },
  failedToSavePrompt: {
    id: 'promptsSettings.failedToSavePrompt',
    defaultMessage: 'Failed to save prompt',
  },
  confirmResetOne: {
    id: 'promptsSettings.confirmResetOne',
    defaultMessage:
      'Are you sure you want to reset this prompt to its default? This cannot be undone.',
  },
  promptResetToDefault: {
    id: 'promptsSettings.promptResetToDefault',
    defaultMessage: 'Prompt reset to default',
  },
  failedToResetPrompt: {
    id: 'promptsSettings.failedToResetPrompt',
    defaultMessage: 'Failed to reset prompt',
  },
  confirmReplaceWithDefault: {
    id: 'promptsSettings.confirmReplaceWithDefault',
    defaultMessage: 'Replace current content with default? Your changes will be lost.',
  },
  confirmUnsavedBack: {
    id: 'promptsSettings.confirmUnsavedBack',
    defaultMessage: 'You have unsaved changes. Are you sure you want to go back?',
  },
  backToList: {
    id: 'promptsSettings.backToList',
    defaultMessage: 'Back to List',
  },
  resetToDefault: {
    id: 'promptsSettings.resetToDefault',
    defaultMessage: 'Reset to Default',
  },
  save: {
    id: 'promptsSettings.save',
    defaultMessage: 'Save',
  },
  editPromptTitle: {
    id: 'promptsSettings.editPromptTitle',
    defaultMessage: 'Edit: {name}',
  },
  customized: {
    id: 'promptsSettings.customized',
    defaultMessage: 'Customized',
  },
  templateTip: {
    id: 'promptsSettings.templateTip',
    defaultMessage:
      'Template variables like {extensionsExample} or {forExample} are replaced with actual values at runtime. Be careful not to remove required variables.',
  },
  editingLabel: {
    id: 'promptsSettings.editingLabel',
    defaultMessage: 'Editing: {name}',
  },
  restoreDefault: {
    id: 'promptsSettings.restoreDefault',
    defaultMessage: 'Restore Default',
  },
  enterPromptContent: {
    id: 'promptsSettings.enterPromptContent',
    defaultMessage: 'Enter prompt content...',
  },
  unsavedChanges: {
    id: 'promptsSettings.unsavedChanges',
    defaultMessage: 'You have unsaved changes',
  },
  promptEditingTitle: {
    id: 'promptsSettings.promptEditingTitle',
    defaultMessage: 'Firm Rules & Patent Prompts',
  },
  promptEditingDescription: {
    id: 'promptsSettings.promptEditingDescription',
    defaultMessage:
      'Customize how PatBeam writes and analyzes patents for your practice. Firm & Practice Rules ships with an active default house style you can tailor or reset anytime, or adjust core Patent Doctrine.',
  },
  practicePromptsHeading: {
    id: 'promptsSettings.practicePromptsHeading',
    defaultMessage: 'Patent Practice',
  },
  advancedEngineHeading: {
    id: 'promptsSettings.advancedEngineHeading',
    defaultMessage: 'Advanced engine prompts',
  },
  advancedEngineHint: {
    id: 'promptsSettings.advancedEngineHint',
    defaultMessage:
      'Low-level system, compaction, and subagent templates use Jinja2 syntax. Only edit if you know what a template variable does.',
  },
  firmStyleLabel: {
    id: 'promptsSettings.firmStyleLabel',
    defaultMessage: 'Firm & Practice Rules',
  },
  patentDoctrineLabel: {
    id: 'promptsSettings.patentDoctrineLabel',
    defaultMessage: 'Patent Doctrine',
  },
  resetAll: {
    id: 'promptsSettings.resetAll',
    defaultMessage: 'Reset All',
  },
  edit: {
    id: 'promptsSettings.edit',
    defaultMessage: 'Edit',
  },
});

export default function PromptsSettingsSection() {
  const intl = useIntl();
  const [prompts, setPrompts] = useState<PromptTemplate[]>([]);
  const [selectedPrompt, setSelectedPrompt] = useState<string | null>(null);
  const [promptData, setPromptData] = useState<PromptContent | null>(null);
  const [content, setContent] = useState('');
  const [hasChanges, setHasChanges] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);

  const fetchPrompts = useCallback(async () => {
    try {
      const prompts = await acpListPrompts();
      setPrompts(prompts);
    } catch (error) {
      console.error('Failed to fetch prompts:', error);
      toast.error(intl.formatMessage(i18n.failedToLoadPrompts));
    }
  }, [intl]);

  useEffect(() => {
    fetchPrompts();
  }, [fetchPrompts]);

  useEffect(() => {
    if (selectedPrompt) {
      const fetchPrompt = async () => {
        try {
          const prompt = await acpGetPrompt(selectedPrompt);
          setPromptData(prompt);
          setContent(prompt.content);
        } catch (error) {
          console.error('Failed to fetch prompt:', error);
          toast.error(intl.formatMessage(i18n.failedToLoadPrompt));
        }
      };
      fetchPrompt();
    }
  }, [selectedPrompt, intl]);

  useEffect(() => {
    if (promptData) {
      setHasChanges(content !== promptData.content);
    }
  }, [content, promptData]);

  const handleResetAll = async () => {
    if (!window.confirm(intl.formatMessage(i18n.confirmResetAll))) {
      return;
    }

    try {
      const customizedPrompts = prompts.filter((p) => p.isCustomized);
      for (const prompt of customizedPrompts) {
        await acpResetPrompt(prompt.name);
      }
      toast.success(intl.formatMessage(i18n.allPromptsReset));
      fetchPrompts();
    } catch (error) {
      console.error('Failed to reset all prompts:', error);
      toast.error(intl.formatMessage(i18n.failedToResetPrompts));
    }
  };

  const handleSave = async () => {
    if (!selectedPrompt) return;
    try {
      await acpSavePrompt(selectedPrompt, content);
      toast.success(intl.formatMessage(i18n.promptSaved));
      setPromptData((prev) => (prev ? { ...prev, content, isCustomized: true } : null));
      fetchPrompts();
    } catch (error) {
      console.error('Failed to save prompt:', error);
      toast.error(intl.formatMessage(i18n.failedToSavePrompt));
    }
  };

  const handleReset = async () => {
    if (!selectedPrompt) return;
    if (!window.confirm(intl.formatMessage(i18n.confirmResetOne))) {
      return;
    }

    try {
      await acpResetPrompt(selectedPrompt);
      if (promptData) {
        setContent(promptData.defaultContent);
        setPromptData({ ...promptData, content: promptData.defaultContent, isCustomized: false });
      }
      fetchPrompts();
      toast.success(intl.formatMessage(i18n.promptResetToDefault));
    } catch (error) {
      console.error('Failed to reset prompt:', error);
      toast.error(intl.formatMessage(i18n.failedToResetPrompt));
    }
  };

  const handleRestoreDefault = () => {
    if (promptData) {
      if (hasChanges) {
        if (!window.confirm(intl.formatMessage(i18n.confirmReplaceWithDefault))) {
          return;
        }
      }
      setContent(promptData.defaultContent);
    }
  };

  const handleBack = () => {
    if (hasChanges) {
      if (!window.confirm(intl.formatMessage(i18n.confirmUnsavedBack))) {
        return;
      }
    }
    setSelectedPrompt(null);
    setPromptData(null);
    setContent('');
  };

  const hasCustomizedPrompts = prompts.some((p) => p.isCustomized);
  const PRACTICE_PROMPT_ORDER = ['firm_style.md', 'patent_doctrine.md'];
  const practicePrompts = PRACTICE_PROMPT_ORDER.map((name) =>
    prompts.find((p) => p.name === name)
  ).filter((p): p is PromptTemplate => Boolean(p));
  const enginePrompts = prompts.filter((p) => !PRACTICE_PROMPT_ORDER.includes(p.name));
  const hasCustomizedEnginePrompts = enginePrompts.some((p) => p.isCustomized);

  const getFriendlyTitle = (promptName: string): string => {
    if (promptName === 'firm_style.md') return intl.formatMessage(i18n.firmStyleLabel);
    if (promptName === 'patent_doctrine.md') return intl.formatMessage(i18n.patentDoctrineLabel);
    return promptName;
  };

  if (selectedPrompt) {
    return (
      <div className="space-y-4 pr-4 pb-8 mt-1">
        <Card className="pb-2 rounded-lg">
          <CardHeader className="pb-4">
            <div className="flex items-center justify-between mb-4">
              <Button
                variant="ghost"
                size="sm"
                onClick={handleBack}
                className="flex items-center gap-2"
              >
                <ArrowLeft className="h-4 w-4" />
                {intl.formatMessage(i18n.backToList)}
              </Button>
              <div className="flex items-center gap-2">
                {promptData?.isCustomized && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={handleReset}
                    className="flex items-center gap-2"
                  >
                    <RotateCcw className="h-4 w-4" />
                    {intl.formatMessage(i18n.resetToDefault)}
                  </Button>
                )}
                <Button onClick={handleSave} disabled={!hasChanges} size="sm">
                  {intl.formatMessage(i18n.save)}
                </Button>
              </div>
            </div>
            <div className="flex items-center gap-2">
              <CardTitle>
                {intl.formatMessage(i18n.editPromptTitle, { name: selectedPrompt })}
              </CardTitle>
              {promptData?.isCustomized && (
                <span className="px-2 py-0.5 text-xs rounded-full bg-blue-500/20 text-blue-600 dark:text-blue-400">
                  {intl.formatMessage(i18n.customized)}
                </span>
              )}
            </div>
          </CardHeader>
          <CardContent className="px-4 space-y-4 flex flex-col h-full">
            <div className="text-sm text-text-secondary bg-background-secondary p-3 rounded-lg">
              <p>
                {intl.formatMessage(i18n.templateTip, {
                  extensionsExample: '{{ extensions }}',
                  forExample: '{% for item in list %}',
                })}
              </p>
            </div>

            <div className="space-y-2 flex-1 flex flex-col min-h-0">
              <div className="flex items-center justify-between">
                <label className="text-sm font-medium">
                  {intl.formatMessage(i18n.editingLabel, { name: selectedPrompt })}
                </label>
                {promptData?.isCustomized && content !== promptData.defaultContent && (
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={handleRestoreDefault}
                    className="text-xs"
                  >
                    {intl.formatMessage(i18n.restoreDefault)}
                  </Button>
                )}
              </div>
              <textarea
                value={content}
                className="w-full flex-1 min-h-[500px] border rounded-md p-3 text-sm font-mono resize-y bg-background-primary text-text-primary border-border-primary focus:outline-none focus:ring-2 focus:ring-blue-500"
                onChange={(e) => setContent(e.target.value)}
                placeholder={intl.formatMessage(i18n.enterPromptContent)}
                spellCheck={false}
              />
            </div>

            {hasChanges && (
              <div className="text-sm text-yellow-600 dark:text-yellow-400">
                {intl.formatMessage(i18n.unsavedChanges)}
              </div>
            )}
          </CardContent>
        </Card>
      </div>
    );
  }

  const renderPromptRow = (prompt: PromptTemplate, friendly = false) => (
    <div
      key={prompt.name}
      className="flex items-center justify-between p-3.5 rounded-lg border border-border-primary hover:bg-background-secondary transition-colors"
    >
      <div className="flex-1 min-w-0">
        <div className="flex items-center gap-2 flex-wrap">
          <h4 className="font-medium text-text-primary truncate">
            {friendly ? getFriendlyTitle(prompt.name) : prompt.name}
          </h4>
          {friendly && (
            <span className="text-xs font-mono text-text-secondary opacity-70">{prompt.name}</span>
          )}
          {prompt.isCustomized && (
            <span className="px-2 py-0.5 text-xs rounded-full bg-blue-500/20 text-blue-600 dark:text-blue-400">
              {intl.formatMessage(i18n.customized)}
            </span>
          )}
        </div>
        <p className="text-sm text-text-secondary mt-0.5">{prompt.description}</p>
      </div>
      <Button
        variant="outline"
        size="sm"
        onClick={() => setSelectedPrompt(prompt.name)}
        className="ml-4 flex-shrink-0"
      >
        {intl.formatMessage(i18n.edit)}
      </Button>
    </div>
  );

  return (
    <div className="space-y-4 pr-4 pb-8 mt-1">
      <Card className="pb-2 rounded-lg border-border-primary">
        <CardHeader className="pb-2">
          <div className="flex items-start gap-3">
            <Scale className="h-5 w-5 text-text-secondary flex-shrink-0 mt-0.5" />
            <div className="flex-1">
              <CardTitle>{intl.formatMessage(i18n.promptEditingTitle)}</CardTitle>
              <p className="text-sm text-text-secondary mt-1.5">
                {intl.formatMessage(i18n.promptEditingDescription)}
              </p>
            </div>
            {hasCustomizedPrompts && (
              <Button
                variant="outline"
                size="sm"
                onClick={handleResetAll}
                className="flex items-center gap-2"
              >
                <RotateCcw className="h-4 w-4" />
                {intl.formatMessage(i18n.resetAll)}
              </Button>
            )}
          </div>
        </CardHeader>
        <CardContent className="px-4 pt-3 space-y-5">
          {practicePrompts.length > 0 && (
            <div className="space-y-2">
              <div className="text-xs font-semibold uppercase tracking-wider text-text-secondary px-1">
                {intl.formatMessage(i18n.practicePromptsHeading)}
              </div>
              {practicePrompts.map((prompt) => renderPromptRow(prompt, true))}
            </div>
          )}

          {enginePrompts.length > 0 && (
            <div className="pt-2 border-t border-border-primary/60">
              <button
                type="button"
                onClick={() => setShowAdvanced((v) => !v)}
                className="flex items-center gap-2 text-xs font-medium text-text-secondary hover:text-text-primary transition-colors py-1"
              >
                {showAdvanced ? (
                  <ChevronDown className="h-3.5 w-3.5" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5" />
                )}
                <span>
                  {intl.formatMessage(i18n.advancedEngineHeading)} ({enginePrompts.length})
                </span>
                {hasCustomizedEnginePrompts && (
                  <span className="px-2 py-0.5 text-[11px] rounded-full bg-blue-500/20 text-blue-600 dark:text-blue-400">
                    {intl.formatMessage(i18n.customized)}
                  </span>
                )}
              </button>

              {showAdvanced && (
                <div className="mt-3 space-y-2.5">
                  <div className="flex items-start gap-2 rounded-md border border-yellow-500/30 bg-yellow-500/10 px-3 py-2 text-xs text-text-secondary">
                    <AlertTriangle className="h-4 w-4 text-yellow-600 dark:text-yellow-400 flex-shrink-0 mt-0.5" />
                    <span>{intl.formatMessage(i18n.advancedEngineHint)}</span>
                  </div>
                  {enginePrompts.map((prompt) => renderPromptRow(prompt, false))}
                </div>
              )}
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
