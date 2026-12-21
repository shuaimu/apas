// A fully editable starter for trying the build, check and release path before
// connecting a model. Only used when the owner explicitly chooses the example.
export const feedback = {
  summary: "A feedback board with voting, status filters, and persistent requests.",
  requirements:
    "Collect requests with a title and details. Users can vote, change progress and filter by status. Retain requests after reload.",
  seed: {
    items: [
      {
        id: 1,
        title: "Preview changes on a phone",
        details: "Check the small screen layout before publishing a version.",
        status: "In progress",
        votes: 18,
      },
      {
        id: 2,
        title: "Export the board as CSV",
        details: "Bring all open requests into the weekly planning meeting.",
        status: "Open",
        votes: 9,
      },
      {
        id: 3,
        title: "Filter requests by status",
        details: "Make it easier to see what has shipped.",
        status: "Done",
        votes: 6,
      },
    ],
  },
  checks: [
    {
      name: "Add a request and keep it after reload",
      steps: [
        { type: "click", label: "New request" },
        { type: "fill", label: "Title", value: "Keyboard shortcuts" },
        { type: "click", label: "Add request" },
        { type: "see", label: "Keyboard shortcuts" },
        { type: "reload" },
        { type: "see", label: "Keyboard shortcuts" },
      ],
    },
    {
      name: "Filter completed work",
      steps: [
        { type: "click", label: "Done" },
        { type: "see", label: "Filter requests by status" },
        { type: "missing", label: "Export the board as CSV" },
      ],
    },
  ],
  tsx: `import { useState } from "react";

type Item = { id: number, title: string, details: string, status: string, votes: number };
type Board = { items: Item[] };
const stages = ["Open", "In progress", "Done"];

export default function App({data, save}: {data: Board, save: (next: Board) => void}) {
  const [filter,setFilter] = useState("All");
  const [adding,setAdding] = useState(false);
  const items = data.items || [];
  const visible = items.filter(i => filter === "All" || i.status === filter);
  function update(item: Item, patch: Partial<Item>) {
    save({...data, items:items.map(i => i.id === item.id ? {...i,...patch} : i)});
  }
  function add(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const title = String(form.get("title")).trim();
    if (!title) return;
    const item = {id:Date.now(),title,details:String(form.get("details")).trim(),votes:1,status:"Open"};
    save({...data,items:[item,...items]});
    setFilter("All");
    setAdding(false);
  }
  return <main>
    <header><span className="mark" aria-hidden="true"><i/><i/><i/></span> Fieldnotes</header>
    <div className="intro">
      <div><h1>Feedback board</h1><p>Share an idea or vote for what comes next.</p></div>
      <button className="primary" onClick={() => setAdding(true)}><b aria-hidden="true">+</b> New request</button>
    </div>
    {adding && <form onSubmit={add}>
      <label>Title<input name="title" autoFocus maxLength={100} required placeholder="What would help you?"/></label>
      <label>Details<textarea name="details" rows={3} maxLength={800} placeholder="Tell us a little more"/></label>
      <footer><button type="button" onClick={() => setAdding(false)}>Cancel</button><button className="primary">Add request</button></footer>
    </form>}
    <nav aria-label="Filter requests">{["All",...stages].map(f =>
      <button key={f} aria-pressed={f===filter} onClick={() => setFilter(f)}>{f}</button>
    )}</nav>
    <section aria-label="Requests">
      {visible.map(item => <article key={item.id}>
        <button className="vote" aria-label={"Vote for " + item.title} onClick={() => update(item,{votes:item.votes+1})}>
          <svg aria-hidden="true" width="16" height="12" viewBox="0 0 16 12"><path d="M3 9l5-5 5 5" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"/></svg>
          {item.votes}
        </button>
        <div className="copy"><h2>{item.title}</h2>{item.details && <p>{item.details}</p>}</div>
        <select aria-label={"Status of " + item.title} className={"stage-" + stages.indexOf(item.status)}
          value={item.status} onChange={e => update(item,{status:e.target.value})}>
          {stages.map(s => <option key={s}>{s}</option>)}
        </select>
      </article>)}
      {!visible.length && <p className="empty">No requests here yet.</p>}
    </section>
  </main>
}`,
  css: `
body{background:#f6f7f9;color:#192632;font-family:ui-sans-serif,system-ui,sans-serif}
main{max-width:880px;margin:auto;padding:clamp(20px,5vw,54px) clamp(15px,4vw,36px)}
header,.intro,nav,footer,.primary{display:flex;align-items:center}
header{gap:10px;font-size:18px;letter-spacing:-.65px;font-weight:740}
.mark{display:flex;gap:3px;align-items:center;justify-content:center;background:#106355;width:32px;height:32px;border-radius:10px;transform:rotate(-6deg)}
.mark i{height:12px;width:3px;background:white;border-radius:5px;transform:rotate(25deg)}
.mark i:nth-child(2){height:20px}
.intro{flex-wrap:wrap;gap:20px;justify-content:space-between;margin:44px 0 32px}
h1,h2,p{margin:0}
h1{font-size:clamp(28px,5vw,38px);line-height:1.1;letter-spacing:-1.5px}
h2{font-size:16px;font-weight:640;letter-spacing:-.3px}
p{font-size:14px;line-height:1.55;color:#596575;margin-top:6px}
button,select{border:0;background:none;color:inherit;font-size:14px;font-weight:560;border-radius:10px;padding:10px 15px}
button:hover{background:#e5ecec}
.primary{background:#106355;color:white;gap:7px;box-shadow:0 2px 4px #1128271f;min-height:42px}
.primary:hover{background:#0d5146}
b{font-size:20px;line-height:1}
nav{gap:3px;margin-bottom:16px;flex-wrap:wrap}
nav button{color:#526070;padding:9px 13px}
nav button[aria-pressed=true]{background:#dee9e6;color:#095b4d}
article,form{background:white;border-radius:16px;padding:22px;border:1px solid #e3e8ec;box-shadow:0 2px 4px #1d2a3904;margin-bottom:12px}
article{display:grid;grid-template-columns:auto 1fr auto;gap:16px;align-items:start}
.vote{background:#f3f6f7;color:#106355;padding:8px;min-width:46px;display:grid;justify-items:center;gap:4px}
.copy{min-width:0;overflow-wrap:anywhere}
select{background:#edf1f6;color:#435976;font-size:12px;padding:7px;cursor:pointer}
.stage-1{background:#fff2d7;color:#845613}
.stage-2{background:#def3e6;color:#166143}
.empty{text-align:center;padding:60px 0}
label{display:block;font-size:14px;font-weight:600;margin-bottom:16px}
input,textarea{display:block;margin-top:6px;border:1px solid #d7dee4;border-radius:8px;width:100%;padding:12px;font-size:16px;font-weight:400}
footer{justify-content:flex-end;gap:8px}
:focus-visible{outline:3px solid #389789;outline-offset:2px}
@media(max-width:600px){article{grid-template-columns:auto 1fr;gap:12px;padding:16px}select{grid-column:2;justify-self:start}nav button{padding:10px 9px;font-size:13px}.intro{margin:28px 0 20px}}
`,
};
