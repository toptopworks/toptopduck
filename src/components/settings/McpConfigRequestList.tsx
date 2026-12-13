import { FormattedMessage } from "react-intl";

import type { PluginMcpConfigRequest } from "../../types/plugins";
import { requestKey } from "./plugin-consent";

/** The `${VAR}` opt-in rows shared by the install and update consent faces.
 *  Nothing is read from the host environment unless a row is checked. */
export function McpConfigRequestList({
  requests,
  selected,
  disabled,
  onToggle,
}: {
  requests: PluginMcpConfigRequest[];
  selected: ReadonlySet<string>;
  disabled: boolean;
  onToggle: (key: string, checked: boolean) => void;
}) {
  return (
    <ul className="space-y-1">
      {requests.map((request) => {
        const key = requestKey(request);
        return (
          <li key={key} className="text-sm">
            <label className="flex cursor-pointer items-start gap-2">
              <input
                type="checkbox"
                className="mt-0.5 size-4 shrink-0 cursor-pointer"
                checked={selected.has(key)}
                disabled={disabled}
                onChange={(event) => onToggle(key, event.target.checked)}
              />
              <span>
                {/* The `${VAR}` is the row's subject and rides the mono code
                    face; the server/key metadata trails muted -- the opt-in
                    verb lives in the checkbox itself and the section hint. */}
                <span className="font-mono text-[13px]">
                  {`$${request.var}`}
                </span>
                <span className="text-muted-foreground">
                  {" · "}
                  <FormattedMessage
                    id="settings.plugins.installDialog.configRequest"
                    defaultMessage="for {server}: {key}"
                    values={{ key: request.key, server: request.server }}
                  />
                  {request.default != null && !request.secret && (
                    <>
                      {" · "}
                      <FormattedMessage
                        id="settings.plugins.installDialog.configDefault"
                        defaultMessage="defaults to {value} if left unchecked"
                        values={{
                          // A package value like the `${VAR}` itself: mono
                          // face, muted like the metadata trail it rides.
                          value: (
                            <span className="font-mono text-[13px]">
                              {request.default}
                            </span>
                          ),
                        }}
                      />
                    </>
                  )}
                  {request.secret && (
                    <>
                      {" · "}
                      <FormattedMessage
                        id="settings.plugins.installDialog.configSecret"
                        defaultMessage="stored in the system credential store"
                      />
                    </>
                  )}
                </span>
              </span>
            </label>
          </li>
        );
      })}
    </ul>
  );
}
