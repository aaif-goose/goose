import React from 'react';
import {
  Bot,
  Brain,
  Camera,
  Code2,
  Eye,
  FileEdit,
  FilePlus,
  FileSpreadsheet,
  FileText,
  Globe,
  Hammer,
  Monitor,
  Save,
  Search,
  SquarePen,
  Terminal,
  Wrench,
} from 'lucide-react';
import type { ToolActionKind } from '../components/toolcalls/toolCallPresentation';

export type ToolIconProps = {
  className?: string;
};

export const getToolActionIcon = (
  action: ToolActionKind,
  toolName?: string
): React.ComponentType<ToolIconProps> => {
  if (toolName) {
    const specific = getSpecificToolIcon(extractToolName(toolName));
    if (specific) return specific;
  }

  switch (action) {
    case 'read':
      return Eye;
    case 'edit':
      return SquarePen;
    case 'command':
      return Terminal;
    case 'search':
      return Search;
    case 'web':
      return Globe;
    case 'code':
      return Code2;
    case 'subagent':
      return Bot;
    case 'thinking':
      return Brain;
    case 'mcp':
      return Hammer;
    default:
      return Wrench;
  }
};

function getSpecificToolIcon(toolName: string): React.ComponentType<ToolIconProps> | null {
  switch (toolName) {
    case 'remember_memory':
      return Save;
    case 'retrieve_memories':
      return Brain;
    case 'computer_control':
      return Monitor;
    case 'screen_capture':
      return Camera;
    case 'pdf_tool':
    case 'docx_tool':
    case 'docs_tool':
      return FileText;
    case 'xlsx_tool':
    case 'sheets_tool':
      return FileSpreadsheet;
    case 'create_file':
      return FilePlus;
    default:
      return null;
  }
}

export const getToolIcon = (toolName: string): React.ComponentType<ToolIconProps> => {
  const specific = getSpecificToolIcon(toolName);
  if (specific) return specific;

  switch (toolName) {
    case 'text_editor':
    case 'update_file':
      return FileEdit;
    case 'shell':
      return Terminal;
    case 'search':
      return Search;
    case 'read':
    case 'load':
      return Eye;
    case 'delegate':
      return Bot;
    default:
      return Wrench;
  }
};

export const getExtensionIcon = (extensionName: string): React.ComponentType<ToolIconProps> => {
  switch (extensionName) {
    case 'developer':
      return Code2;
    case 'memory':
      return Brain;
    case 'computercontroller':
      return Monitor;
    default:
      return Hammer;
  }
};

export const extractToolName = (toolCallName: string): string => {
  const lastIndex = toolCallName.lastIndexOf('__');
  return lastIndex === -1 ? toolCallName : toolCallName.substring(lastIndex + 2);
};

export const extractExtensionName = (toolCallName: string): string => {
  const lastIndex = toolCallName.lastIndexOf('__');
  return lastIndex === -1 ? '' : toolCallName.substring(0, lastIndex);
};

export const getToolCallIcon = (
  toolCallName: string,
  useExtensionIcon: boolean = false
): React.ComponentType<ToolIconProps> => {
  if (useExtensionIcon) {
    const extensionName = extractExtensionName(toolCallName);
    return getExtensionIcon(extensionName);
  }

  const toolName = extractToolName(toolCallName);
  return getToolIcon(toolName);
};
