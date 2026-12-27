import { ask } from './dialog.ts';
import { el } from './dom.ts';
import type { Plan } from './model.ts';

const verbs = { update: 'Change', delete: 'Delete', insert: 'Add' } as const;

export function rows(count: number): string {
  return `${count.toLocaleString('en')} ${count === 1 ? 'row' : 'rows'}`;
}

/** Shows every row that will be touched, and what goes along. `true` when somebody agrees. */
export async function review(plan: Plan, isProduction: boolean): Promise<boolean> {
  const deletes = plan.steps.filter(({ verb }) => verb === 'delete').length;
  const all = deletes === plan.steps.length;
  const action = deletes === 0 ? 'Save' : `${all ? 'Delete' : 'Save and delete'} ${rows(deletes)}`;
  const answer = await ask({
    title: `${rows(plan.steps.length)} in ${plan.table}`,
    isWide: true,
    body: [
      isProduction ? el('p', { class: 'warning' }, 'Production') : undefined,
      ...plan.along.map((along) =>
        el('p', { class: 'warning' }, `${along.rule}: ${rows(along.rows)} in ${along.table}`),
      ),
      ...plan.triggers.map((name) => el('p', { class: 'warning' }, `Trigger: ${name}`)),
      plan.atomic
        ? undefined
        : el('p', { class: 'warning' }, 'No transaction: cannot be taken back'),
      el(
        'ol',
        { class: 'steps', with: { tabindex: 0 } },
        ...plan.steps.map((step) =>
          el(
            'li',
            { with: { 'data-verb': step.verb } },
            el('span', { class: 'step-name' }, `${verbs[step.verb]} ${step.row}`),
            el('code', {}, step.statement),
          ),
        ),
      ),
    ],
    action,
    kind: deletes > 0 || isProduction ? 'danger' : 'primary',
    accept: () => true,
  });
  return answer === true;
}
