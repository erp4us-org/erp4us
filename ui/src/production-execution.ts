import {
  Component,
  computed,
  effect,
  inject,
  input,
  signal,
  untracked,
} from '@angular/core';
import { FormControl, FormRecord, ReactiveFormsModule } from '@angular/forms';
import {
  LucideClipboardCheck,
  LucidePlay,
  LucideRefreshCw,
} from '@lucide/angular';
import {
  decodeCompletion,
  decodeReadiness,
  decodeRelease,
  ExecutionCommand,
  ExecutionHttpError,
  ExecutionPreview,
  inputPin,
  measuredPieces,
  ownerId,
  ownerIssue,
  ownerRequest,
} from './execution-preview-api';
import type {
  ExecutionAccess,
  MeasuredRun,
  Readiness,
  RecordedRun,
  ReleasedRun,
  RunRef,
} from './execution-preview-api';
import type { ExecutionMessage } from './execution-preview-messages';
import { Feedback } from './ui';

type Read<T> =
  { value: T; issue?: never } | { value?: never; issue: ExecutionMessage };
type ReleaseCommand = { expected_plan_id: string };
const wholePieces = () => new FormControl('', { nonNullable: true });

@Component({
  selector: 'erp-production-execution',
  imports: [
    Feedback,
    ReactiveFormsModule,
    LucideClipboardCheck,
    LucidePlay,
    LucideRefreshCw,
  ],
  templateUrl: './production-execution.html',
  styles: `
    section {
      overflow-wrap: anywhere;
    }
    .input-evidence {
      overflow: auto;
    }
    table {
      width: 100%;
    }
    th,
    td {
      padding: 0.35rem;
      text-align: start;
    }
    label {
      display: block;
      margin-block-start: 0.75rem;
    }
    input {
      max-width: 100%;
    }
  `,
})
export class ProductionExecution {
  readonly orderId = input.required<string>();
  readonly lineId = input.required<string>();
  readonly sku = input.required<RunRef['sku']>();
  readonly planId = input<string | null>(null);
  readonly preview = inject(ExecutionPreview);
  readonly text = this.preview.texts;
  readonly pin = inputPin;
  readonly readiness = signal<Read<Readiness> | null>(null);
  readonly release = signal<Read<ReleasedRun> | null>(null);
  readonly completion = signal<Read<RecordedRun> | null>(null);
  readonly busy = signal(false);
  readonly notice = signal<ExecutionMessage | null>(null);
  readonly pendingRelease = signal<ExecutionCommand<ReleaseCommand> | null>(
    null,
  );
  readonly pendingCompletion = signal<ExecutionCommand<MeasuredRun> | null>(
    null,
  );
  readonly actuals = new FormRecord<FormControl<string>>({
    output: wholePieces(),
  });
  private formRun?: string;
  private readonly basis = computed(() => {
    const ref: RunRef = {
      order: this.orderId(),
      line: this.lineId(),
      sku: this.sku(),
      plan: this.planId(),
    };
    const access = this.preview.access();
    if (
      !access ||
      !(access.readiness || access.runRead) ||
      !ownerId(ref.order) ||
      !ownerId(ref.line) ||
      (ref.plan !== null && !ownerId(ref.plan))
    )
      return null;
    return {
      ref,
      access,
      readinessPath: `/v1/inventory/reservations/${ref.order}/${ref.line}/material-plan/execution-readiness/${ref.sku}/A`,
      runPath: `/v1/manufacturing/orders/${ref.order}/lines/${ref.line}/production-runs/${ref.sku}/A`,
    };
  });
  private current?: {
    basis: NonNullable<ReturnType<ProductionExecution['basis']>>;
    signal: AbortSignal;
  };

  constructor() {
    effect((onCleanup) => {
      const basis = this.basis();
      this.readiness.set(null);
      this.release.set(null);
      this.completion.set(null);
      this.pendingRelease.set(null);
      this.pendingCompletion.set(null);
      this.notice.set(null);
      this.busy.set(false);
      this.formRun = undefined;
      this.actuals.reset();
      this.current = undefined;
      if (!basis) return;
      const lifetime = new AbortController();
      onCleanup(() => lifetime.abort());
      this.current = { basis, signal: lifetime.signal };
      untracked(() => void this.refresh());
    });
  }

  private active(
    current: typeof this.current,
  ): current is NonNullable<typeof this.current> {
    return (
      !!current &&
      !current.signal.aborted &&
      this.basis() === current.basis &&
      this.preview.credentialStillCurrent()
    );
  }

  private async read<T>(
    path: string,
    access: ExecutionAccess,
    signal: AbortSignal,
    decode: (body: unknown) => T,
    absent: ExecutionMessage,
    conflict: ExecutionMessage = 'conflict',
  ): Promise<Read<T>> {
    try {
      return {
        value: await ownerRequest(path, access.headers, signal, decode),
      };
    } catch (error) {
      const issue = ownerIssue(error);
      return {
        issue:
          issue === 'absent' ? absent : issue === 'conflict' ? conflict : issue,
      };
    }
  }

  async refresh() {
    const current = this.current;
    if (!this.active(current) || this.busy()) return;
    this.busy.set(true);
    this.notice.set(null);
    this.readiness.set(null);
    this.release.set(null);
    this.completion.set(null);
    const {
      basis: { ref, access, readinessPath, runPath },
      signal,
    } = current;
    const [readiness, release] = await Promise.all([
      access.readiness
        ? this.read(
            readinessPath,
            access,
            signal,
            (raw) => decodeReadiness(raw, ref),
            'readinessMissing',
            'readinessIneligible',
          )
        : null,
      access.runRead
        ? this.read(
            `${runPath}/release`,
            access,
            signal,
            (raw) => decodeRelease(raw, ref),
            'releaseMissing',
          )
        : null,
    ]);
    if (!this.active(current)) return;
    this.readiness.set(readiness);
    this.release.set(release);
    if (release?.value) {
      this.pendingRelease.set(null);
      this.prepareActuals(release.value);
      const instruction = release.value;
      const completion = await this.read(
        `${runPath}/completion`,
        access,
        signal,
        (raw) => decodeCompletion(raw, ref, instruction),
        'completionMissing',
      );
      if (!this.active(current)) return;
      this.completion.set(completion);
      if (completion.value) this.pendingCompletion.set(null);
      const pending = this.pendingCompletion();
      if (pending && pending.payload.run_id !== instruction.id) {
        this.completion.set({ issue: 'conflict' });
      }
    }
    this.busy.set(false);
  }

  private prepareActuals(release: ReleasedRun) {
    if (this.formRun === release.id) return;
    this.formRun = release.id;
    for (const key of Object.keys(this.actuals.controls)) {
      if (key !== 'output') this.actuals.removeControl(key);
    }
    this.actuals.reset();
    for (const row of release.inputs)
      this.actuals.addControl(inputPin(row), wholePieces());
  }

  readonly canRelease = computed(() => {
    const access = this.basis()?.access;
    const readiness = this.readiness()?.value;
    return (
      !!access?.release &&
      this.release()?.issue === 'releaseMissing' &&
      (readiness?.state === 'ready' || this.pendingRelease() !== null)
    );
  });

  async releaseRun() {
    const current = this.current;
    if (!this.active(current) || this.busy() || !this.canRelease()) return;
    const {
      basis: { ref, access, runPath },
      signal,
    } = current;
    const evidence = this.readiness()?.value;
    let command = this.pendingRelease();
    if (!command) {
      if (!evidence || evidence.state !== 'ready') return;
      command = new ExecutionCommand({ expected_plan_id: evidence.plan });
    }
    const expected = { ...ref, plan: command.payload.expected_plan_id };
    this.busy.set(true);
    this.notice.set(null);
    try {
      const released = await ownerRequest(
        `${runPath}/release`,
        access.headers,
        signal,
        (raw) => decodeRelease(raw, expected),
        command.body(),
      );
      if (!this.active(current)) return;
      this.release.set({ value: released });
      this.pendingRelease.set(null);
      this.prepareActuals(released);
      const completion = await this.read(
        `${runPath}/completion`,
        access,
        signal,
        (raw) => decodeCompletion(raw, expected, released),
        'completionMissing',
      );
      if (this.active(current)) this.completion.set(completion);
    } catch (error) {
      if (!this.active(current)) return;
      const issue = ownerIssue(error);
      this.pendingRelease.set(issue === 'unavailable' ? command : null);
      if (issue === 'denied') this.release.set({ issue });
      if (issue !== 'unavailable') this.readiness.set(null);
      this.notice.set(
        error instanceof ExecutionHttpError && error.code === 'inputs_blocked'
          ? 'blocked'
          : issue === 'unavailable'
            ? 'uncertain'
            : issue === 'absent'
              ? 'conflict'
              : issue,
      );
    } finally {
      if (this.active(current)) this.busy.set(false);
    }
  }

  async recordCompletion() {
    const current = this.current;
    const run = this.release()?.value;
    if (
      !this.active(current) ||
      !run ||
      this.busy() ||
      !current.basis.access.complete ||
      this.completion()?.issue !== 'completionMissing'
    )
      return;
    const {
      basis: { ref, access, runPath },
      signal,
    } = current;
    let command = this.pendingCompletion();
    if (!command) {
      const values = this.actuals.getRawValue();
      const output = values['output'];
      const inputs = run.inputs.map(({ sku, revision }) => ({
        sku,
        revision,
        pieces: values[inputPin({ sku, revision })] ?? '',
      }));
      if (
        !measuredPieces(output) ||
        !inputs.every((row) => measuredPieces(row.pieces))
      ) {
        this.notice.set('invalid');
        return;
      }
      command = new ExecutionCommand({
        run_id: run.id,
        unit: 'EA',
        output_pieces: output,
        inputs,
      });
    }
    this.busy.set(true);
    this.notice.set(null);
    try {
      const recorded = await ownerRequest(
        `${runPath}/completion`,
        access.headers,
        signal,
        (raw) => decodeCompletion(raw, ref, run),
        command.body(),
      );
      if (!this.active(current)) return;
      this.pendingCompletion.set(null);
      this.completion.set({ value: recorded });
    } catch (error) {
      if (!this.active(current)) return;
      const issue = ownerIssue(error);
      const variance =
        error instanceof ExecutionHttpError &&
        error.code === 'quantity_variance';
      this.pendingCompletion.set(issue === 'unavailable' ? command : null);
      if (
        issue === 'denied' ||
        (!variance && issue === 'conflict') ||
        issue === 'absent'
      ) {
        this.completion.set({
          issue: issue === 'denied' ? 'denied' : 'conflict',
        });
      }
      this.notice.set(
        variance
          ? 'variance'
          : issue === 'unavailable'
            ? 'uncertain'
            : issue === 'absent'
              ? 'conflict'
              : issue,
      );
    } finally {
      if (this.active(current)) this.busy.set(false);
    }
  }
}
