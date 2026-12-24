import { z } from 'zod';
import type { DependencyAction, DependencyCandidate, DependencyDecision, DependencyKind, ForgeSpecVm, WorkflowNodeDsl } from '@/types';

export const FILE_DEPENDENCIES = ['document', 'template', 'script', 'skill', 'command', 'agent'] as const;
export const EXTERNAL_DEPENDENCIES = ['cli', 'mcp', 'skill', 'command', 'agent', 'hook'] as const;
export const executableKinds = new Set<DependencyKind>(['script', 'cli', 'mcp']);
export const DEPENDENCY_LIMIT = 64;
export const PURPOSE_LIMIT = 1024;
export const NAME_LIMIT = 256;
export const STAGE_ID = /^[A-Za-z0-9_-]{1,64}$/;
export const MAX_PLANNED_STAGES = 10;

const isFile = (kind: DependencyKind) => FILE_DEPENDENCIES.some(item => item === kind);
const isExternal = (kind: DependencyKind) => EXTERNAL_DEPENDENCIES.some(item => item === kind);
export const validText = (value: string, limit: number) => !!value && value.length <= limit * 2 && value.trim() === value && !/[\p{Cc}\u{202a}-\u{202e}\u{2066}-\u{2069}]/u.test(value) && [...value].length <= limit;
const text = (limit: number) => z.string().refine(value => validText(value, limit));
const portableDependency = z.strictObject({
  id: z.string().regex(/^[a-zA-Z0-9._:-]{1,128}$/).refine(id => id !== '.' && id !== '..'),
  kind: z.enum([...FILE_DEPENDENCIES, ...EXTERNAL_DEPENDENCIES]),
  name: text(NAME_LIMIT),
  purpose: text(PURPOSE_LIMIT),
  usage: z.enum(['optional', 'required']),
  digest: z.string().regex(/^[a-f0-9]{64}$/).nullish(),
}).refine(item => item.digest ? isFile(item.kind) : isExternal(item.kind));

/** JSON and canvas accept portable definitions only. Runtime availability is a separate check. */
export function validNodeDependencies(node: WorkflowNodeDsl): boolean {
  if (!('dependencies' in node) || node.dependencies === undefined) return true;
  if (node.type !== 'worker' || !Array.isArray(node.dependencies) || node.dependencies.length > DEPENDENCY_LIMIT) return false;
  const seen = new Set<string>();
  for (const dependency of node.dependencies) {
    if (!portableDependency.safeParse(dependency).success || seen.has(dependency.id)) return false;
    seen.add(dependency.id);
  }
  return true;
}

export function dependencyActions(candidate: DependencyCandidate, allowInternalize: boolean): DependencyAction[] {
  const actions: DependencyAction[] = [];
  if (candidate.status === 'available' && candidate.digest && isFile(candidate.kind)) {
    if (allowInternalize) actions.push('internalize');
    actions.push('retain');
  }
  if (['available', 'external', 'unavailable'].includes(candidate.status) && isExternal(candidate.kind)) actions.push('external');
  actions.push('omit');
  return actions;
}

export function bindsStage(action: DependencyAction) {
  return action === 'retain' || action === 'external';
}

export function validDisposition(decisions: DependencyDecision[], actions: DependencyAction[], stages?: Set<string>): boolean {
  const action = decisions[0]?.action;
  if (!action || !actions.includes(action)) return false;
  const seen = new Set<string>();
  return decisions.every(item => {
    if (item.action !== action || !validText(item.purpose, PURPOSE_LIMIT)) return false;
    if (!bindsStage(action)) return decisions.length === 1 && item.stageId == null && item.usage === 'optional';
    const stage = item.stageId;
    if (!stage || seen.has(stage) || (stages ? !stages.has(stage) : !STAGE_ID.test(stage))) return false;
    seen.add(stage);
    return item.usage === 'required' || item.usage === 'optional';
  });
}

/** Only explicit local decisions live here. The preview owner is keyed by project/task UUID. */
export type ReviewEdits = {
  revision: number;
  approved: Map<string, DependencyDecision[]>;
  editing?: string;
};

export function dependencyReview(spec: ForgeSpecVm, edits: ReviewEdits | null) {
  const interview = spec.consensus !== undefined;
  const stages = interview ? undefined : new Set((spec.workflows ?? []).flatMap(workflow =>
    workflow.stages.flatMap(stage => stage.id ? [stage.id] : [])));
  const baseline = new Map<string, DependencyDecision[]>();
  for (const item of spec.dependencyPlan ?? []) {
    const list = baseline.get(item.candidateId);
    if (list) list.push(item);
    else baseline.set(item.candidateId, [item]);
  }
  const draft: ReviewEdits = edits && edits.revision === spec.revision ? edits : { revision: spec.revision ?? 0, approved: new Map() };
  let pending = 0;
  const decisions: DependencyDecision[] = [];
  const counts = new Map<string, number>();
  const ids = new Set<string>();
  const rows = (spec.dependencyCandidates ?? []).map(candidate => {
    ids.add(candidate.id);
    const suggestion = baseline.get(candidate.id) ?? [];
    const items = draft.approved.get(candidate.id) ?? suggestion;
    const actions = dependencyActions(candidate, interview || suggestion[0]?.action === 'internalize');
    const valid = validDisposition(items, actions, stages);
    const approved = valid && (!interview || draft.approved.has(candidate.id));
    if (!approved) pending++;
    else for (const item of items) {
      decisions.push(item);
      if (item.stageId) counts.set(item.stageId, (counts.get(item.stageId) ?? 0) + 1);
    }
    return { candidate, suggestion, items, actions, approved, valid };
  });
  const invalid = ids.size !== rows.length || [...baseline.keys()].some(id => !ids.has(id))
    || (interview && counts.size > MAX_PLANNED_STAGES) || [...counts.values()].some(count => count > DEPENDENCY_LIMIT);
  const ready = !pending && !invalid && !draft.editing;
  return { rows, draft, decisions, stages, pending, invalid, ready, dirty: draft.approved.size > 0 || !!draft.editing };
}

export type DependencyReview = ReturnType<typeof dependencyReview>;
