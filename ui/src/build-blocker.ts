import {
  Component,
  computed,
  effect,
  inject,
  input,
  signal,
} from '@angular/core';
import { LucideRefreshCw } from '@lucide/angular';
import { ArticleApi } from './article-api';
import {
  readAllocation,
  readShortagePaths,
  validOrderLine,
  type AllocationSnapshot,
  type MaterialHold,
  type OrderLine,
  type OwnerRead,
  type ShortagePaths,
} from './material-allocation-api';
import type { Message } from './messages';
import { Preferences } from './preferences';

type Pending = { status: 'loading' };
type Failure = Exclude<OwnerRead<never>, { status: 'ok' }>;
type View =
  | Pending
  | Failure
  | {
      status: 'ok';
      snapshot: AllocationSnapshot;
      first: MaterialHold | null;
      others: MaterialHold[];
      path: OwnerRead<ShortagePaths> | Pending;
    };
type Target = {
  line: OrderLine;
  context: ReturnType<ArticleApi['scopedContext']>;
  mayReadPaths: boolean;
};
const statusMessages = {
  loading: 'busy',
  denied: 'buildEvidenceDenied',
  unknown: 'buildEvidenceUnknown',
  unavailable: 'buildEvidenceUnavailable',
  stale: 'buildEvidenceStale',
} satisfies Record<Pending['status'] | Failure['status'], Message>;

@Component({
  selector: 'erp-build-blocker',
  imports: [LucideRefreshCw],
  template: `
    @if (active()) {
      <section
        class="card build-blocker"
        [attr.aria-label]="t()('buildQuestion')"
      >
        <h2>{{ t()('buildQuestion') }}</h2>
        @let answer = view();
        @if (answer.status === 'ok') {
          @if (answer.first; as first) {
            <div role="status">
              <h3>
                {{ first.missing }} {{ t()('buildMissing') }} · {{ first.sku }}
              </h3>
              <dl>
                <dt>{{ t()('reservationRequested') }}</dt>
                <dd>{{ first.required }} EA</dd>
                <dt>{{ t()('reservationReserved') }}</dt>
                <dd>{{ first.held }} EA</dd>
              </dl>
            </div>
            @let path = answer.path;
            @if (path.status === 'ok') {
              <h3>
                {{
                  t()(
                    path.data.attribution === 'single_affected_path'
                      ? 'buildPath'
                      : 'buildPaths'
                  )
                }}
              </h3>
              @if (path.data.attribution === 'contributing_paths') {
                <p>{{ t()('buildSharedPathNote') }}</p>
              }
              @for (occurrence of path.data.paths; track occurrence.reference) {
                <ol
                  [attr.aria-label]="
                    t()(
                      path.data.attribution === 'single_affected_path'
                        ? 'buildPath'
                        : 'buildPaths'
                    )
                  "
                >
                  @for (segment of occurrence.segments; track $index) {
                    <li>
                      {{ segment.sku }}
                      @if (segment.revision) {
                        / {{ segment.revision }}
                      }
                    </li>
                  }
                </ol>
              }
            } @else {
              <p role="status">
                {{
                  t()(
                    path.status === 'loading'
                      ? 'busy'
                      : path.status === 'denied'
                        ? 'buildPathDenied'
                        : 'buildPathUnavailable'
                  )
                }}
              </p>
            }
            @if (answer.others.length) {
              <details>
                <summary>{{ t()('buildOtherShortages') }}</summary>
                <ul>
                  @for (item of answer.others; track item.sku) {
                    <li>
                      {{ item.missing }} {{ t()('buildMissing') }} ·
                      {{ item.sku }}
                    </li>
                  }
                </ul>
              </details>
            }
          } @else {
            <p role="status">{{ t()('buildNoShortage') }}</p>
          }
          <p>
            {{ t()('buildSource') }} · {{ answer.snapshot.product }} /
            {{ answer.snapshot.productRevision }} · {{ t()('buildAsOf') }}:
            <time [attr.datetime]="answer.snapshot.asOf">{{
              displayTime(answer.snapshot.asOf)
            }}</time>
          </p>
        } @else {
          <p role="status">{{ t()(statusMessages[answer.status]) }}</p>
        }
        <button
          type="button"
          (click)="refresh()"
          [attr.aria-disabled]="answer.status === 'loading' ? 'true' : null"
        >
          <svg lucideRefreshCw aria-hidden="true"></svg
          >{{ t()('buildRefresh') }}
        </button>
      </section>
    }
  `,
})
export class BuildBlocker {
  private readonly api = inject(ArticleApi);
  private readonly preferences = inject(Preferences);
  readonly t = this.preferences.t;
  readonly target = input.required<OrderLine>();
  readonly statusMessages = statusMessages;
  private readonly attempt = signal(0);
  private readonly result = signal<{ target: Target; view: View } | null>(null);
  readonly active = computed(() => {
    this.attempt();
    const line = this.target();
    const context = this.api.scopedContext();
    const mayReadPaths = this.api.canPlan();
    return this.api.canReadMaterialAllocation() && validOrderLine(line)
      ? { line, context, mayReadPaths }
      : null;
  });
  readonly view = computed<View>(() => {
    const result = this.result();
    return result && result.target === this.active()
      ? result.view
      : { status: 'loading' };
  });

  constructor() {
    effect((onCleanup) => {
      const target = this.active();
      if (!target) return;
      const control = new AbortController();
      onCleanup(() => control.abort());
      const access = {
        headers: this.api.requestHeaders(),
        signal: control.signal,
      };
      void this.load(target, access);
    });
  }

  refresh() {
    if (this.view().status !== 'loading')
      this.attempt.update((count) => count + 1);
  }

  displayTime(instant: string) {
    return new Intl.DateTimeFormat(this.preferences.locale(), {
      dateStyle: 'medium',
      timeStyle: 'long',
      timeZone: 'UTC',
    }).format(new Date(instant));
  }

  private async load(
    target: Target,
    access: Parameters<typeof readAllocation>[1],
  ) {
    const { mayReadPaths } = target;
    const show = (view: View) => {
      if (!access.signal.aborted && target === this.active())
        this.result.set({ target, view });
    };
    const result = await readAllocation(target.line, access);
    if (result.status !== 'ok') return show(result);
    const snapshot = result.data;
    const [first, ...others] = snapshot.materials.filter(
      (row) => row.missing !== '0',
    );
    const view: Extract<View, { status: 'ok' }> = {
      status: 'ok',
      snapshot,
      first: first ?? null,
      others,
      path: mayReadPaths ? { status: 'loading' } : { status: 'denied' },
    };
    show(view);
    if (
      !mayReadPaths ||
      !first ||
      access.signal.aborted ||
      target !== this.active()
    )
      return;
    const path = await readShortagePaths(target.line, access, snapshot, first);
    if (path.status === 'stale') return show(path);
    show({ ...view, path });
  }
}
