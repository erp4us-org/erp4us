import {
  afterNextRender,
  Component,
  computed,
  effect,
  ElementRef,
  inject,
  Injector,
  input,
  linkedSignal,
  viewChild,
} from '@angular/core';
import {
  LucideCheck,
  LucideClipboardList,
  LucideRefreshCw,
  LucideSearch,
} from '@lucide/angular';
import { ArticleApi } from './article-api';
import { readBoundedJson } from './bounded-json';
import type { Message } from './messages';
import { Preferences } from './preferences';
import {
  matchesPreparation,
  postedReceipt,
  receiptAllocation,
  receiptConflict,
  receiptId,
  receiptIntent,
  receiptIntentAbsent,
  receiptLineKey,
  receiptPieces,
  receiptSource,
  sameReceipt,
  type ConfirmReceipt,
  type PrepareReceipt,
  type ReceiptAllocation,
  type ReceiptIntent,
  type ReceiptSourceLine,
} from './purchase-receipt-api';
import {
  receiptMessages,
  type ReceiptMessage,
} from './purchase-receipt-messages';
import { Feedback } from './ui';

const MAX_RECEIPT_RESPONSE_BYTES = 16 * 1024;

interface Access {
  plan: string;
  sourcePath: string;
  allocationBase: string;
  headers: Record<string, string>;
  control: AbortController;
}
type Attempt = (
  | { kind: 'prepare'; command: PrepareReceipt }
  | { kind: 'confirm'; command: ConfirmReceipt }
) & { retryable: boolean };
type IntentSnapshot =
  { state: 'unchecked' | 'absent' | 'unavailable' } | ReceiptIntent;
interface View {
  lines: readonly ReceiptSourceLine[];
  selected: ReceiptSourceLine | null;
  intent: IntentSnapshot;
  attempt: Attempt | null;
  draft: string;
  denied: boolean;
  busy: 'source' | 'read' | 'intent' | 'write' | null;
  feedback: Message | ReceiptMessage | null;
  current: ReceiptAllocation | null;
  readFeedback: Message;
}
const empty = (): View => ({
  lines: [],
  selected: null,
  intent: { state: 'unchecked' },
  attempt: null,
  draft: '',
  denied: false,
  busy: null,
  feedback: null,
  current: null,
  readFeedback: 'receiptNotChecked',
});

@Component({
  selector: 'erp-receipt-allocation',
  template: ` @let row = allocation();
    <dl>
      <dt>{{ t()('receiptLineOpen') }}:</dt>
      <dd>{{ row.line_open_pieces }} EA</dd>
      <dt>{{ t()('receiptPlanHeld') }}:</dt>
      <dd>{{ row.plan_held_pieces }} EA</dd>
      <dt>{{ t()('receiptPlanShortage') }}:</dt>
      <dd>{{ row.plan_remaining_shortage_pieces }} EA</dd>
      <dt>{{ t()('receiptAllocated') }}:</dt>
      <dd>{{ row.receipt_allocated_pieces }} EA</dd>
      <dt>{{ t()('receiptSequence') }}:</dt>
      <dd>{{ row.through_receipt_sequence }}</dd>
    </dl>`,
  styles: [
    `
      dl {
        margin-block: 0.5rem;
      }
    `,
  ],
})
class ReceiptAllocationDetails {
  readonly allocation = input.required<ReceiptAllocation>();
  readonly t = inject(Preferences).t;
}

@Component({
  selector: 'erp-purchase-receipt',
  imports: [
    Feedback,
    ReceiptAllocationDetails,
    LucideCheck,
    LucideClipboardList,
    LucideRefreshCw,
    LucideSearch,
  ],
  templateUrl: './purchase-receipt.html',
  styles: [
    `
      :host {
        display: block;
      }
      .receiving {
        margin-block: 1.25rem;
        overflow-wrap: anywhere;
      }
      .receiving section {
        margin-block: 1rem;
      }
      .receiving label {
        display: block;
        margin-block-start: 0.75rem;
      }
      .receiving select,
      .receiving input {
        max-width: 100%;
      }
    `,
  ],
})
export class PurchaseReceiptPanel {
  readonly planId = input.required<string>();
  readonly orderId = input.required<string>();
  readonly lineId = input.required<string>();
  private readonly api = inject(ArticleApi);
  private readonly injector = inject(Injector);
  private readonly preferences = inject(Preferences);
  readonly t = this.preferences.t;
  readonly rt = computed(() => {
    const local = receiptMessages[this.preferences.locale()],
      shared = this.t();
    return (key: Message | ReceiptMessage) =>
      Object.hasOwn(local, key)
        ? local[key as ReceiptMessage]
        : shared(key as Message);
  });
  readonly lineKey = receiptLineKey;
  readonly validPieces = receiptPieces;
  private readonly confirmButton =
    viewChild<ElementRef<HTMLButtonElement>>('confirmButton');

  private readonly access = computed<Access | null>(() => {
    const plan = this.planId(),
      order = this.orderId(),
      line = this.lineId();
    const grant = this.api.grant();
    this.api.scopedContext();
    if (
      !grant ||
      !this.api.freshCredential() ||
      !this.api.canReadReservation() ||
      !this.api.canReadMaterialPlan() ||
      ![plan, order, line, grant.tenant_id, grant.organization_id].every(
        receiptId,
      )
    )
      return null;
    return {
      plan,
      sourcePath: `/v1/procurement/proposals/by-plan/${plan}/purchase-orders/receipt-source`,
      allocationBase: `/v1/inventory/reservations/${order}/${line}/material-plan/purchase-orders`,
      headers: this.api.requestHeaders(),
      control: new AbortController(),
    };
  });
  readonly view = linkedSignal({ source: this.access, computation: empty });
  readonly visible = computed(
    () => !!this.access() && this.api.canDiscoverReceiptSource(),
  );
  readonly canRead = this.api.canReadReceiptAllocation;
  readonly canPost = this.api.canPostPurchaseReceipt;

  constructor() {
    effect((onCleanup) => {
      const access = this.access();
      if (access) onCleanup(() => access.control.abort());
    });
  }

  private active(access: Access) {
    return (
      access === this.access() &&
      !access.control.signal.aborted &&
      this.api.credentialStillCurrent()
    );
  }

  private request(
    access: Access,
    path: string,
    command?: PrepareReceipt | ConfirmReceipt,
  ) {
    return fetch(path, {
      method: command ? 'POST' : 'GET',
      body: command ? JSON.stringify(command) : undefined,
      headers: {
        ...access.headers,
        ...(command ? { 'Content-Type': 'application/json' } : {}),
      },
      signal: AbortSignal.any([
        access.control.signal,
        AbortSignal.timeout(command ? 12000 : 6000),
      ]),
      redirect: 'error',
      cache: 'no-store',
    });
  }

  private patch(values: Partial<View>) {
    this.view.update((view) => ({ ...view, ...values }));
  }

  private denied(access: Access, response: Response) {
    if (response.status !== 401 && response.status !== 403) return false;
    access.control.abort();
    this.view.set({ ...empty(), denied: true });
    return true;
  }

  private linePath(access: Access, line: ReceiptSourceLine) {
    return `${access.allocationBase}/${line.purchase_order_id}/lines/${line.purchase_line_id}/receipts`;
  }

  async discover() {
    const access = this.access();
    if (
      !access ||
      !this.active(access) ||
      !this.visible() ||
      this.view().busy ||
      this.view().lines.length
    )
      return;
    this.view.set({ ...empty(), busy: 'source', feedback: 'busy' });
    try {
      const response = await this.request(access, access.sourcePath);
      if (!this.active(access) || this.denied(access, response)) return;
      if (response.status === 404) {
        this.patch({ feedback: 'receiptSourceMissing' });
        return;
      }
      const lines =
        response.status === 200
          ? receiptSource(
              await readBoundedJson(response, MAX_RECEIPT_RESPONSE_BYTES),
              access.plan,
            )
          : null;
      if (this.active(access))
        this.patch({
          lines: lines ?? [],
          feedback: lines ? null : 'receiptSourceUnavailable',
        });
    } catch {
      if (this.active(access))
        this.patch({ feedback: 'receiptSourceUnavailable' });
    } finally {
      if (this.active(access)) this.patch({ busy: null });
    }
  }

  select(key: string) {
    const access = this.access(),
      view = this.view();
    if (!access || !this.active(access) || view.busy || view.attempt) return;
    const selected =
      view.lines.find((line) => receiptLineKey(line) === key) ?? null;
    this.view.set({ ...empty(), lines: view.lines, selected });
    if (selected && this.canPost()) void this.reopen();
  }

  changePieces(pieces: string) {
    if (!this.view().busy && !this.view().attempt)
      this.patch({ draft: pieces });
  }

  async reopen() {
    const access = this.access(),
      { selected, busy, attempt } = this.view();
    if (!access || !this.active(access) || !selected || !this.canPost() || busy)
      return;
    this.patch({ busy: 'intent', feedback: 'busy' });
    try {
      const response = await this.request(
        access,
        `${this.linePath(access, selected)}/intent`,
      );
      if (!this.active(access) || this.denied(access, response)) return;
      const snapshot: IntentSnapshot =
        response.status === 200
          ? (receiptIntent(
              await readBoundedJson(response, MAX_RECEIPT_RESPONSE_BYTES),
              access.plan,
              selected,
            ) ?? { state: 'unavailable' })
          : {
              state: (await receiptIntentAbsent(response))
                ? 'absent'
                : 'unavailable',
            };
      if (!this.active(access)) return;
      if (snapshot.state === 'absent' || snapshot.state === 'unavailable') {
        // Neither absence nor an unreadable snapshot clears an exact command
        // after an uncertain write, or allows another physical lot.
        this.patch({
          intent: snapshot,
          feedback:
            snapshot.state === 'absent'
              ? 'receiptIntentAbsent'
              : 'receiptIntentUnavailable',
        });
      } else if (
        snapshot.state === 'prepared' ||
        snapshot.state === 'confirmed'
      ) {
        this.reconcile(snapshot, attempt);
      }
    } catch {
      if (this.active(access))
        this.patch({
          intent: { state: 'unavailable' },
          feedback: 'receiptIntentUnavailable',
        });
    } finally {
      if (this.active(access)) this.patch({ busy: null });
    }
  }

  private reconcile(snapshot: ReceiptIntent, attempt: Attempt | null) {
    if (attempt?.kind === 'prepare') {
      if (!attempt.retryable) {
        // Once the owner reports a different intent, quantity alone cannot
        // establish that a later snapshot belongs to this attempt.
        this.mismatch(attempt);
        return;
      }
      if (
        snapshot.state === 'confirmed' &&
        snapshot.receipt.receipt_id === attempt.command.acknowledged_receipt_id
      ) {
        // The predecessor is not evidence about preparation of the next lot.
        this.patch({ intent: snapshot, feedback: null });
        return;
      }
      if (!matchesPreparation(snapshot, attempt.command)) {
        this.mismatch(attempt);
        return;
      }
    } else if (attempt?.kind === 'confirm') {
      if (
        snapshot.state === 'prepared' &&
        sameReceipt(snapshot.lot, attempt.command)
      ) {
        // A prepared snapshot cannot rule out an in-flight confirmation.
        this.patch({ intent: snapshot, feedback: null });
        return;
      }
      if (
        snapshot.state !== 'confirmed' ||
        !sameReceipt(snapshot.receipt, attempt.command)
      ) {
        this.mismatch(attempt);
        return;
      }
    }
    this.acceptIntent(snapshot);
  }

  private mismatch(attempt: Attempt) {
    this.patch({
      intent: { state: 'unavailable' },
      attempt: { ...attempt, retryable: false },
      feedback: 'receiptIntentMismatch',
    });
  }

  private acceptIntent(intent: ReceiptIntent) {
    this.patch({
      intent,
      attempt: null,
      draft: '',
      feedback: intent.state === 'confirmed' ? 'receiptRecorded' : null,
    });
  }

  async read() {
    const access = this.access(),
      line = this.view().selected;
    if (
      !access ||
      !this.active(access) ||
      !line ||
      !this.canRead() ||
      this.view().busy
    )
      return;
    this.patch({ busy: 'read', current: null, readFeedback: 'busy' });
    try {
      const response = await this.request(access, this.linePath(access, line));
      if (!this.active(access) || this.denied(access, response)) return;
      if (response.status === 404) {
        this.patch({ readFeedback: 'receiptNoneObserved' });
        return;
      }
      const current =
        response.status === 200
          ? receiptAllocation(
              await readBoundedJson(response, MAX_RECEIPT_RESPONSE_BYTES),
              access.plan,
              line,
            )
          : null;
      if (this.active(access))
        this.patch({
          current,
          readFeedback: current
            ? 'receiptReadSnapshot'
            : 'receiptReadUnavailable',
        });
    } catch {
      if (this.active(access))
        this.patch({ readFeedback: 'receiptReadUnavailable' });
    } finally {
      if (this.active(access)) this.patch({ busy: null });
    }
  }

  prepare() {
    const { busy, attempt, draft, intent } = this.view();
    if (
      busy ||
      attempt ||
      !this.visible() ||
      !receiptPieces(draft) ||
      (intent.state !== 'absent' && intent.state !== 'confirmed')
    )
      return;
    void this.write(
      {
        kind: 'prepare',
        retryable: true,
        command: {
          pieces: draft,
          acknowledged_receipt_id:
            intent.state === 'confirmed' ? intent.receipt.receipt_id : null,
        },
      },
      false,
    );
  }

  confirm() {
    const { busy, attempt, intent } = this.view();
    if (busy || attempt || intent.state !== 'prepared') return;
    void this.write(
      { kind: 'confirm', retryable: true, command: intent.lot },
      false,
    );
  }

  retry() {
    const { attempt } = this.view();
    if (attempt?.retryable) void this.write(attempt, true);
  }

  private async write(attempt: Attempt, retry: boolean) {
    const access = this.access(),
      { selected, busy } = this.view();
    if (!access || !this.active(access) || !selected || !this.canPost() || busy)
      return;
    const path = this.linePath(access, selected);
    this.patch({
      attempt,
      busy: 'write',
      feedback: 'busy',
      current: null,
      readFeedback: 'receiptNotChecked',
    });
    try {
      const response = await this.request(
        access,
        attempt.kind === 'prepare' ? `${path}/intent` : path,
        attempt.command,
      );
      if (!this.active(access) || this.denied(access, response)) return;
      if (response.status === 201 || response.status === 200) {
        const body = await readBoundedJson(
          response,
          MAX_RECEIPT_RESPONSE_BYTES,
        );
        if (!this.active(access)) return;
        if (attempt.kind === 'prepare') {
          const snapshot = receiptIntent(body, access.plan, selected);
          if (
            snapshot &&
            (response.status === 200 || snapshot.state === 'prepared') &&
            matchesPreparation(snapshot, attempt.command)
          ) {
            this.acceptIntent(snapshot);
            if (snapshot.state === 'prepared')
              afterNextRender(
                () => {
                  if (this.active(access) && this.view().intent === snapshot)
                    this.confirmButton()?.nativeElement.focus();
                },
                { injector: this.injector },
              );
            return;
          }
        } else {
          const receipt = postedReceipt(body, access.plan, selected);
          if (receipt && sameReceipt(receipt, attempt.command)) {
            this.acceptIntent({ state: 'confirmed', receipt });
            return;
          }
        }
      } else if (response.status === 409) {
        const feedback = receiptConflict(
          await readBoundedJson(response, MAX_RECEIPT_RESPONSE_BYTES),
        );
        if (!this.active(access)) return;
        if (feedback === 'receiptIntentMismatch') this.mismatch(attempt);
        else if (feedback) {
          // A definitive first prepare rejection cannot replace the slot.
          // Retrying after any uncertainty does not have that guarantee.
          this.patch({
            feedback,
            ...(attempt.kind === 'prepare' && !retry ? { attempt: null } : {}),
          });
        } else this.patch({ feedback: 'receiptUnknown' });
        return;
      }
      this.patch({
        feedback:
          response.status === 404
            ? 'receiptLineMissing'
            : response.status === 400 || response.status === 413
              ? 'receiptInvalidCommand'
              : 'receiptUnknown',
      });
    } catch {
      if (this.active(access)) this.patch({ feedback: 'receiptUnknown' });
    } finally {
      if (this.active(access)) this.patch({ busy: null });
    }
  }
}
