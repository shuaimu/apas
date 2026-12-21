import { useState } from "react";
import { ArrowUp, Cpu, LoaderCircle, Plug, RotateCcw } from "lucide-react";
import type { Library, Preview } from "./api";

interface FormProps {
  library: Library;
  busy: boolean;
  submit: (request: {
    name: string;
    prompt: string;
    provider: string;
    modelRevision: string;
    attempts: number;
    retire: string[];
  }) => Promise<void>;
  connections: () => void;
  change?: boolean;
  previous?: string;
  preview?: Preview;
  initial?: string;
}

export function BuilderForm({
  library,
  busy,
  submit,
  connections,
  change = false,
  previous,
  preview,
  initial = "",
}: FormProps) {
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState(initial);
  const [revision, setRevision] = useState(
    () => (library.models.find((m) => m.id === previous) ?? library.models[0])?.revision ?? "",
  );
  const [attempts, setAttempts] = useState(2);
  const [retire, setRetire] = useState<string[]>([]);
  const configured = library.models.find((m) => m.revision === revision);
  const size = new TextEncoder().encode(prompt).length;
  const valid = size <= 8000 && prompt.trim() && (change || name.trim()) && configured && !busy;
  return (
    <form
      className={"a-prompt" + (change ? " a-change" : "")}
      onSubmit={(event) => {
        event.preventDefault();
        if (valid && configured)
          void submit({
            name: name.trim(),
            prompt: prompt.trim(),
            provider: configured.id,
            modelRevision: revision,
            attempts,
            retire,
          });
      }}
    >
      {!change && (
        <input
          aria-label="App name"
          type="text"
          placeholder="App name"
          maxLength={80}
          required
          value={name}
          onChange={(e) => setName(e.target.value)}
          disabled={busy}
        />
      )}
      <textarea
        aria-label={change ? "Describe a change" : "Describe your app"}
        rows={change ? 3 : 4}
        placeholder={
          change ? "What should change?" : "Build a project tracker with deadlines, priorities and a weekly view…"
        }
        value={prompt}
        onChange={(e) => setPrompt(e.target.value)}
        required
        disabled={busy}
      />
      {size > 8000 && (
        <p role="alert" className="a-error">
          Shorten your request to 8,000 bytes.
        </p>
      )}
      {change && !!preview?.source.checks.length && (
        <details className="a-retire">
          <summary>Existing checks · {preview.source.checks.length - retire.length} kept</summary>
          <p>Uncheck a flow only if this change intentionally removes it.</p>
          {preview.source.checks.map(({ name }) => (
            <label key={name}>
              <input
                type="checkbox"
                checked={!retire.includes(name)}
                disabled={busy}
                onChange={(e) =>
                  setRetire(e.target.checked ? retire.filter((n) => n !== name) : [...retire, name])
                }
              />
              {name}
            </label>
          ))}
        </details>
      )}
      <div className="a-compose-row">
        {library.models.length ? (
          <label className="a-select">
            <Cpu size={15} />
            <select
              aria-label="Model"
              disabled={busy}
              value={configured ? revision : ""}
              onChange={(e) => setRevision(e.target.value)}
            >
              {!configured && (
                <option disabled value="">
                  Choose a model
                </option>
              )}
              {library.models.map((m) => (
                <option key={m.id} value={m.revision}>
                  {m.model} · {m.id}
                </option>
              ))}
            </select>
          </label>
        ) : (
          <button className="a-button a-plain" type="button" onClick={connections}>
            <Plug size={16} />
            Connect a model
          </button>
        )}
        {configured && (
          <label className="a-select">
            <RotateCcw size={14} />
            <select
              aria-label="Maximum model calls"
              disabled={busy}
              value={attempts}
              onChange={(e) => setAttempts(Number(e.target.value))}
            >
              <option value={1}>No repairs</option>
              <option value={2}>1 repair</option>
              <option value={3}>2 repairs</option>
            </select>
          </label>
        )}
        <button
          type="submit"
          className="a-button a-primary"
          disabled={!valid}
          aria-label={change ? "Build change" : "Build app"}
        >
          {!change && "Build app"}
          {busy ? <LoaderCircle size={17} className="a-spin" /> : <ArrowUp size={16} />}
        </button>
      </div>
      {configured && (
        <p className="a-allowance">
          Up to {attempts} model {attempts === 1 ? "call" : "calls"} · {library.outputLimit.toLocaleString()}{" "}
          output tokens per call · 5 min
        </p>
      )}
    </form>
  );
}
