export const V2_FILES_CSS = `.v2-files{display:flex;flex-direction:column;gap:var(--space-4);min-inline-size:0}
.v2-files .v2-card h2,.v2-files[data-file-manager]~* .v2-card h2{font-size:16px;line-height:1.3}
.v2-files .v2-card h3{font-size:14px;line-height:1.4}
.v2-files .v2-field,.v2-files[data-file-manager]~* .v2-field{gap:var(--space-1)}
.v2-files .v2-field>label:not(:has(>input)),.v2-files[data-file-manager]~* .v2-field>label:not(:has(>input)),.v2-directory-privacy-user .v2-field__label{padding-inline:13px;font-size:13px;line-height:1.25;font-weight:600}
.v2-files :is(.v2-field>p,.v2-field__help),.v2-files[data-file-manager]~* :is(.v2-field>p,.v2-field__help,[role=status]){font-size:13px;line-height:1.5;color:var(--muted)}
.v2-files :is(.v2-btn,.v2-file-views>a,summary,[data-file-workspace-action],[data-directory-privacy-action]),.v2-files[data-file-manager]~* .v2-btn{min-inline-size:44px;min-block-size:44px;transition-property:background-color,border-color,color,box-shadow,opacity,transform;transition-duration:140ms;transition-timing-function:ease-out}
.v2-files :is(.v2-num,[data-file-manager-table] td,output,[data-file-detail=size],[data-file-detail=modified],[data-file-detail=mode],[data-xp-slot=bytes]){font-variant-numeric:tabular-nums}
.v2-files bdi{unicode-bidi:isolate;overflow-wrap:anywhere}
.v2-files .v2-file-time{unicode-bidi:isolate;white-space:nowrap;display:inline-block}
.v2-files [data-state=failed],.v2-files [data-state=uncertain]{color:var(--bad)}
.v2-files [data-dragging="true"]{opacity:.45}
.v2-files [role=status]:empty,.v2-files p[data-file-status][hidden],.v2-files [data-file-filter-empty][hidden]{display:none}
.v2-files [data-trash-empty]{display:flex;flex-direction:column;align-items:center;gap:8px;padding:var(--space-3);text-align:center}
.v2-file-views{display:inline-flex;flex-wrap:wrap;gap:4px;padding:3px;border:1px solid var(--line);border-radius:var(--radius-control);background:var(--subtle)}
.v2-file-views>a{display:inline-flex;align-items:center;gap:6px;min-inline-size:44px;min-block-size:44px;padding-inline:12px;border-radius:var(--radius-chip);color:var(--muted);font-size:13px;font-weight:600;text-decoration:none;white-space:nowrap}
.v2-file-views>a:hover{color:var(--text);background:var(--surface)}
.v2-file-views>a[aria-current=page]{background:var(--surface);color:var(--text);box-shadow:var(--shadow)}
.v2-file-explorer{display:flex;flex-direction:column;min-inline-size:0;border:1px solid var(--line);border-radius:var(--radius-card);background:var(--surface);box-shadow:var(--shadow);overflow:hidden}
.v2-file-ribbon{display:flex;flex-direction:column;gap:4px;padding:2px 12px;border-block-end:1px solid var(--line);background:var(--subtle)}
.v2-file-ribbon__row{display:flex;flex-wrap:wrap;align-items:center;gap:6px;min-inline-size:0}
.v2-file-ribbon .v2-btn{white-space:nowrap}
.v2-file-ribbon .v2-btn:not(.v2-btn--icon){padding-inline:8px;font-size:13px;gap:4px}
.v2-file-nav-group{display:flex;flex:1 1 180px;align-items:center;gap:4px;min-inline-size:0}
.v2-file-toolbar,.v2-file-actions{display:flex;flex-wrap:wrap;align-items:center;gap:4px}
.v2-file-location{display:flex;flex:1 1 130px;align-items:center;gap:2px;min-block-size:44px;min-inline-size:0;padding-inline:4px;border:1px solid var(--line-strong);border-radius:var(--radius-control);background:var(--surface);direction:ltr;overflow:hidden}
.v2-file-home-btn{flex:0 1 auto;min-inline-size:44px;min-block-size:44px;max-inline-size:100%;gap:6px;padding-inline:8px;overflow:hidden;font-size:13px;line-height:20px;color:var(--text)}
.v2-file-home-btn>bdi{min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.v2-file-location__sep{flex:none;color:var(--muted);font-family:var(--font-mono);font-size:13px}
.v2-file-location__rel{flex:0 1 auto;min-inline-size:0;font-size:13px;line-height:20px;color:var(--text-2);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.v2-file-crumbs{display:none;flex:1 1 auto;min-inline-size:0;list-style:none;margin:0;padding:0;align-items:center;gap:2px;overflow-x:auto}
.v2-file-crumbs[data-has-segments="true"]{display:flex}
.v2-file-crumbs[data-has-segments="true"]~.v2-file-location__rel,.v2-file-crumbs[data-file-crumbs][data-has-segments="true"]{flex:1 1 auto}
.v2-file-crumb__item{display:inline-flex;align-items:center;gap:2px;flex:none}
.v2-file-crumb__sep{color:var(--muted);font-family:var(--font-mono);font-size:12px}
.v2-file-crumb__btn{min-inline-size:44px;min-block-size:44px;padding-inline:8px;border:0;background:transparent;box-shadow:none;font-size:12px;color:var(--accent)}
.v2-file-location>.v2-btn--icon{flex:none;margin-inline-start:auto;border:0;background:transparent;box-shadow:none}
.v2-file-location>.v2-btn--icon+[data-action="copy-current-path"]{margin-inline-start:0}
.v2-file-view-switch{display:inline-flex;align-items:center;padding:2px;border:1px solid var(--line);border-radius:var(--radius-control);background:var(--surface)}
.v2-file-view-switch .v2-btn{border:0;box-shadow:none;background:transparent;color:var(--muted)}
.v2-file-view-switch .v2-btn[aria-pressed="true"]{background:var(--accent-soft);color:var(--accent)}
.v2-files[data-file-manager] .v2-file-view-controls{display:flex;align-items:center;gap:4px;flex:0 1 140px;min-inline-size:110px}
.v2-file-filter-label{position:relative;display:flex;align-items:center;flex:1 1 110px;min-inline-size:110px;margin:0}
.v2-file-filter-label>.v2-icon{position:absolute;inset-inline-start:12px;color:var(--muted);pointer-events:none}
.v2-file-filter-label>input[type=search]{inline-size:100%;min-block-size:44px;padding-inline:34px 10px;font-size:13px}
.v2-file-selection-summary{display:none;align-items:center;gap:6px;font-size:12px;color:var(--text-2);white-space:nowrap}
.v2-files:not(:has([data-file-selected])) .v2-file-selection-summary,.v2-file-bulk[hidden],.v2-file-clipboard[hidden]{display:none}
.v2-files:has([data-file-selected]) .v2-file-selection-summary:not([hidden]){display:inline-flex}
.v2-files [data-file-filter-empty]:not([hidden]){padding:6px 12px;border-radius:var(--radius-chip);background:var(--subtle);font-size:13px;color:var(--muted)}
.v2-file-bulk,.v2-file-clipboard{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px;padding:6px 12px;border-radius:var(--radius-control);border:1px solid var(--accent-line);background:var(--accent-soft)}
.v2-file-clipboard{border-color:var(--ok-line);background:var(--ok-soft)}
.v2-file-clipboard__text{font-size:13px;font-weight:600;color:var(--text)}
.v2-file-clipboard__actions{display:flex;flex-wrap:wrap;align-items:center;gap:6px}
.v2-file-bulk__sep{inline-size:1px;block-size:24px;background:var(--accent-line);margin-inline:2px}
.v2-file-statusbar{display:flex;flex-direction:column;gap:6px}
.v2-file-statusbar:not(:has(>:not([hidden]))){display:none}
.v2-file-statusbar>p[data-file-status]:not([hidden]){margin:0;padding:8px 14px;border-block-start:1px solid var(--line);font-size:13px}
.v2-file-browser{display:grid;grid-template-columns:minmax(216px,252px) minmax(0,1fr);min-inline-size:0;align-items:stretch}
.v2-file-browser--trash{grid-template-columns:minmax(0,1fr)}
.v2-file-tree-disclosure{display:flex;flex-direction:column;min-inline-size:0;border-inline-end:1px solid var(--line);background:var(--subtle)}
.v2-file-tree-disclosure__sum{display:none;align-items:center;justify-content:flex-start;gap:8px;inline-size:100%;min-block-size:44px;padding:8px 14px;border:0;border-radius:0;background:transparent;font-size:13px;font-weight:600;color:var(--text-2);cursor:pointer;box-shadow:none}
.v2-file-tree-pane{display:flex;flex-direction:column;flex:1 1 auto;justify-content:space-between;gap:12px;padding:10px;min-inline-size:0}
.v2-file-tree,.v2-file-tree ul{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:2px}
.v2-file-tree__branch{padding-inline-start:14px;margin-inline-start:12px;border-inline-start:1px solid var(--line)}
.v2-file-tree__btn{display:flex;align-items:center;gap:8px;inline-size:100%;min-inline-size:44px;min-block-size:44px;padding-inline:8px;border:1px solid transparent;border-radius:var(--radius-chip);background:transparent;color:var(--text-2);font-size:13px;text-align:start;cursor:pointer;transition:background-color 120ms ease-out,border-color 120ms ease-out,color 120ms ease-out}
.v2-file-tree__btn:hover{background:var(--surface);color:var(--text)}
.v2-file-tree__btn[aria-current="location"]{background:var(--accent-soft);border-color:var(--accent-line);color:var(--accent);font-weight:600}
.v2-file-tree__chev{flex:none;color:var(--muted);display:inline-flex}
.v2-file-tree__glyph{flex:none;color:var(--accent);display:inline-flex}
.v2-file-tree__label{flex:1 1 auto;min-inline-size:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.v2-file-tree__footer{padding-block-start:8px;border-block-start:1px solid var(--line)}
.v2-file-tree__trash-link{display:flex;align-items:center;gap:8px;min-inline-size:44px;min-block-size:44px;padding-inline:10px;border-radius:var(--radius-chip);color:var(--text-2);font-size:13px;font-weight:500;text-decoration:none}
.v2-file-tree__trash-link:hover{background:var(--surface);color:var(--text)}
.v2-file-canvas{display:flex;flex-direction:column;min-inline-size:0;min-block-size:320px;position:relative}
.v2-file-canvas[data-drop-target="true"],.v2-file-tree__btn[data-drop-target="true"],.v2-file-card[data-drop-target="true"],.v2-table[data-file-manager-table] tr[data-drop-target="true"],.v2-file-crumb__btn[data-drop-target="true"],.v2-btn[data-action="parent-directory"][data-drop-target="true"]{outline:2px solid var(--accent-fill);outline-offset:-2px;background:var(--accent-soft)}
.v2-file-canvas>.v2-table-scroll{border-top:0;flex:1 1 auto;min-block-size:108px}
@media(min-width:601px){.v2-files [data-file-manager-table]{min-inline-size:740px}}
.v2-files [data-file-manager-table] thead th{padding:1px 10px}
.v2-files [data-file-manager-table] thead th:first-child{padding-inline:10px 4px;inline-size:52px}
.v2-file-sort-btn{display:inline-flex;align-items:center;justify-content:flex-start;gap:4px;inline-size:100%;min-inline-size:44px;min-block-size:44px;padding:0 6px;border:0;border-radius:var(--radius-chip);background:transparent;color:var(--muted);font-size:12px;font-weight:600;cursor:pointer;white-space:nowrap}
.v2-file-sort-btn:hover{background:var(--surface);color:var(--text)}
.v2-file-sort-btn[data-sort-dir="asc"] .v2-file-sort-ind::after{content:"↑";color:var(--accent)}
.v2-file-sort-btn[data-sort-dir="desc"] .v2-file-sort-ind::after{content:"↓";color:var(--accent)}
.v2-files .v2-table :is(th,td){text-align:start;vertical-align:middle;padding:6px 10px}
.v2-files .v2-table td:last-child{min-inline-size:190px;text-align:end}
.v2-files[data-file-manager] [data-file-manager-table] :is(th,td):nth-child(3){text-align:end}
.v2-files[data-file-manager] [data-file-manager-table] td:first-child label,.v2-files[data-file-manager] [data-file-manager-table] th:first-child label{display:inline-flex;align-items:center;justify-content:center;min-inline-size:44px;min-block-size:44px}
.v2-files[data-file-manager] [data-file-manager-table] :is([data-xp-slot=kind],.v2-file-path){display:block;overflow-wrap:anywhere}
.v2-files [data-file-manager-table] td:is(:nth-child(3),:nth-child(5),:nth-child(6)){white-space:nowrap}
.v2-files [data-file-manager-table] tr[data-file-selected]{background:var(--accent-soft)}
.v2-files [data-file-manager-table] tr[data-file-cut="true"]{opacity:.55}
.v2-file-entry{display:flex;align-items:center;gap:10px;min-inline-size:0}
.v2-file-tile{flex:none;display:inline-flex;align-items:center;justify-content:center;inline-size:32px;block-size:32px;border-radius:8px;background:var(--sunken);color:var(--text-2)}
.v2-file-tile--lg{inline-size:44px;block-size:44px;border-radius:10px}
.v2-file-tile[data-file-tile="folder"]{background:var(--accent-soft);color:var(--accent)}
.v2-file-tile[data-file-tile="folder"] svg{fill:currentColor;fill-opacity:.18}
.v2-file-tile[data-file-tile="code"]{background:var(--accent-soft);color:var(--text)}
.v2-file-tile[data-file-tile="archive"]{background:var(--warn-soft);color:var(--warn)}
.v2-file-tile[data-file-tile="image"]{background:var(--ok-soft);color:var(--ok)}
.v2-file-tile[data-file-tile="link"]{background:var(--sunken);color:var(--muted)}
.v2-file-entry__text{display:flex;flex-direction:column;gap:2px;min-inline-size:0}
.v2-file-entry__text [data-xp-slot="name"]{font-weight:600;font-size:13px;white-space:nowrap}
.v2-file-entry__kind{font-size:12px;color:var(--muted)}
.v2-file-rename-input{min-block-size:var(--target);inline-size:min(260px,100%);padding:2px 8px;border:1.5px solid var(--accent-fill);border-radius:6px;background:var(--surface);color:var(--text);font-family:var(--font-mono);font-size:13px}
.v2-files [data-file-workspace-action],.v2-files [data-directory-privacy-action]{display:inline-flex;align-items:center;justify-content:center;min-inline-size:44px;min-block-size:44px;padding:0 10px;border:1px solid var(--line-strong);border-radius:var(--radius-control);background:var(--surface);color:var(--text);font:inherit;font-size:13px;font-weight:600;cursor:pointer}
.v2-files [data-file-manager-table] td:last-child>.v2-btn{margin-block:2px;margin-inline-end:4px;padding-inline:10px;font-size:13px}
.v2-files [data-file-manager-table] td:last-child>.v2-file-row-menu{padding-inline:0}
.v2-file-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(168px,1fr));gap:12px;padding:16px}
.v2-file-grid[hidden]{display:none}
.v2-file-card{display:flex;flex-direction:column;gap:10px;padding:12px;border:1px solid var(--line);border-radius:var(--radius-card);background:var(--surface);cursor:pointer;transition:border-color 120ms ease-out,background-color 120ms ease-out,box-shadow 120ms ease-out}
.v2-file-card:hover{background:var(--subtle);border-color:var(--line-strong);box-shadow:var(--shadow)}
.v2-file-card[data-file-selected]{border-color:var(--accent-fill);background:var(--accent-soft)}
.v2-file-card[data-file-cut="true"]{opacity:.55}
.v2-file-card__head{display:flex;align-items:center;justify-content:space-between;gap:6px}
.v2-file-card__check{display:inline-flex;align-items:center;justify-content:center;min-inline-size:44px;min-block-size:44px}
.v2-file-card__menu{border:0;background:transparent;box-shadow:none}
.v2-file-card__body{display:flex;flex-direction:column;gap:4px;min-inline-size:0}
.v2-file-card__name{font-size:13px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.v2-file-card__meta{display:flex;align-items:center;justify-content:space-between;gap:6px;font-size:12px;color:var(--muted)}
.v2-file-card__foot{display:flex;align-items:center;justify-content:space-between;gap:6px;padding-block-start:8px;border-block-start:1px solid var(--line);font-size:11px;color:var(--muted)}
.v2-file-canvas__foot{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px;padding:10px 16px;border-block-start:1px solid var(--line);background:var(--subtle);font-size:12px;color:var(--muted)}
.v2-file-menu{position:fixed;inset-block-start:var(--xp-menu-y,0px);inset-inline-start:var(--xp-menu-x,0px);z-index:120;min-inline-size:228px;max-inline-size:calc(100vw - 16px);max-block-size:calc(100dvh - 16px);overflow-y:auto;list-style:none;margin:0;padding:6px;border:1px solid var(--line-strong);border-radius:var(--radius-card);background:var(--surface);color:var(--text);box-shadow:var(--v2-elev);display:flex;flex-direction:column;gap:2px}
.v2-file-menu[hidden]{display:none}
.v2-file-menu__sep{block-size:1px;margin:4px;background:var(--line)}
.v2-file-menu__item{display:flex;align-items:center;gap:10px;inline-size:100%;min-inline-size:44px;min-block-size:44px;padding:0 10px;border:0;border-radius:var(--radius-chip);background:transparent;color:var(--text);font-size:13px;font-weight:500;text-align:start;cursor:pointer}
.v2-file-menu__item:hover,.v2-file-menu__item:focus-visible{background:var(--subtle);color:var(--text)}
.v2-file-menu__item--danger{color:var(--bad);font-weight:600}
.v2-file-menu__item--danger:hover,.v2-file-menu__item--danger:focus-visible{background:var(--bad-soft);color:var(--bad)}
.v2-file-menu__icon{flex:none;display:inline-flex;color:var(--muted)}
.v2-file-menu__item--danger .v2-file-menu__icon{color:var(--bad)}
.v2-file-menu__label{flex:1 1 auto}
.v2-file-menu__key{font-size:11px;color:var(--muted)}
.v2-files .v2-file-purge{color:var(--bad);border-color:transparent;background:transparent}
.v2-file-details{display:grid;grid-template-columns:minmax(0,1.618fr) minmax(0,1fr);gap:var(--space-3)}
.v2-file-details__primary{display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}
.v2-file-editor{display:flex;flex-direction:column;gap:var(--space-3);padding:var(--v2-panel-padding)}
.v2-file-editor--fullscreen{position:fixed;inset:16px;z-index:95;margin:0;border-radius:var(--radius-card);background:var(--surface);border:1px solid var(--line-strong);box-shadow:var(--v2-elev);overflow:auto}
.v2-file-editor__bar{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px 12px}
.v2-file-editor__identity{display:flex;flex-wrap:wrap;align-items:center;gap:8px;min-inline-size:0}
.v2-file-editor__badge{padding:2px 8px;border-radius:var(--radius-pill);background:var(--accent-soft);color:var(--accent);font-size:11px;font-weight:700}
.v2-file-editor__path{font-size:13px;font-weight:600;color:var(--text);overflow-wrap:anywhere}
.v2-file-editor__dirty{padding:2px 8px;border-radius:var(--radius-pill);background:var(--warn-soft);color:var(--warn);font-size:11px;font-weight:600}
.v2-file-editor__tools{display:flex;flex-wrap:wrap;align-items:center;gap:6px}
.v2-file-editor__tools .v2-btn[aria-pressed="true"]{border-color:var(--accent);background:var(--accent-soft);color:var(--accent)}
.v2-file-editor__find{display:flex;flex-wrap:wrap;align-items:center;gap:6px;padding:8px 10px;border-radius:var(--radius-control);border:1px solid var(--line);background:var(--subtle)}
.v2-file-editor__find-field{flex:1 1 140px;min-inline-size:120px}
.v2-file-editor__find-field>input{inline-size:100%}
.v2-file-editor__find-count{font-size:12px;color:var(--muted);padding-inline:4px}
.v2-file-editor__surface{display:grid;grid-template-columns:48px minmax(0,1fr);border-radius:12px;border:1px solid var(--nav-line);background:var(--code);overflow:hidden}
.v2-file-editor__gutter{grid-column:1;grid-row:1;margin:0;padding:42px 8px 14px;border-inline-end:1px solid var(--nav-line);background:var(--code);color:var(--code-muted);font-size:12px;line-height:20px;text-align:end;user-select:none;overflow:hidden;direction:ltr}
.v2-file-editor__code-col{grid-column:2;grid-row:1;display:flex;flex-direction:column;gap:8px;min-inline-size:0;padding-block-start:12px}
.v2-file-editor__code-col>label{padding-inline:12px;font-size:13px;line-height:1.25;font-weight:600;color:var(--code-muted)}
.v2-files #jailed-code-editor{inline-size:100%;min-block-size:320px;padding:10px 12px 14px;border:0;border-radius:0;background:var(--code);color:var(--code-text);caret-color:var(--code-text);font-size:13px;line-height:20px;white-space:pre;tab-size:2;text-align:match-parent;text-align:-webkit-match-parent;overflow:auto;resize:vertical}
.v2-files #jailed-code-editor[data-wrap="true"]{white-space:pre-wrap;overflow-wrap:anywhere}
.v2-file-editor__status{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px 16px;padding:8px 12px;border-radius:var(--radius-control);background:var(--subtle);font-size:12px;color:var(--text-2)}
.v2-file-editor__quota{display:inline-flex;align-items:center;gap:10px}
.v2-file-editor__quota>progress{inline-size:96px}
.v2-file-editor__check{display:flex;align-items:center;gap:8px;min-block-size:var(--target);font-weight:400}
.v2-file-editor__foot{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px}
.v2-file-fields{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--space-2)}
.v2-files[data-file-manager] :is(.v2-file-view-details,.v2-file-view-uploads,.v2-file-view-side,.v2-file-side__stack):not([hidden]){display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}
.v2-files[data-file-manager] .v2-file-view-details>div{display:flex;align-items:center;flex-wrap:wrap;gap:var(--space-2)}
.v2-files[data-file-manager] .v2-file-view-details,.v2-files[data-file-manager] .v2-file-view-uploads,.v2-files[data-file-manager] .v2-file-view-closed{padding:var(--v2-panel-padding);border:1px solid var(--line);border-radius:var(--radius-card);background:var(--surface)}
.v2-files[data-file-manager] .v2-file-view-uploads__head{display:flex;align-items:center;justify-content:space-between;gap:var(--space-2);inline-size:100%}
.v2-files[data-file-manager] .v2-file-view-details :is(h2,dl,dd),.v2-files[data-file-manager] .v2-file-view-uploads h2,.v2-files[data-file-manager] .v2-file-view-closed h2{margin:0}
.v2-files[data-file-manager] .v2-file-view-details>h2,.v2-files[data-file-manager] .v2-file-view-uploads__head>h2,.v2-files[data-file-manager] .v2-file-view-closed>h2{font-size:16px}
.v2-files[data-file-manager] .v2-file-view-details dl{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--space-2)}
.v2-files[data-file-manager] .v2-file-view-details dl>div{display:flex;flex-direction:column;gap:var(--space-1);min-inline-size:0;text-align:start}
.v2-files[data-file-manager] .v2-file-view-details dt{font-size:12px;color:var(--muted)}
.v2-files[data-file-manager] .v2-file-view-details dd{font-size:13px;overflow-wrap:anywhere}
.v2-files[data-file-manager] .v2-file-view-permissions{inline-size:100%;border-collapse:collapse;font-size:13px}
.v2-files[data-file-manager] .v2-file-view-permissions caption{padding-block-end:var(--space-1);font-size:13px;font-weight:600;text-align:start}
.v2-files[data-file-manager] .v2-file-view-permissions thead th{font-size:12px;color:var(--muted);background:var(--subtle)}
.v2-files[data-file-manager] .v2-file-view-permissions :is(th,td){padding:var(--space-1);text-align:center;border-block-end:1px solid var(--line)}
.v2-files[data-file-manager] .v2-file-view-permissions th:first-child{text-align:start}
.v2-files[data-file-manager] .v2-file-view-uploads:not([hidden]){display:flex;flex-direction:column;gap:var(--space-1)}
.v2-files[data-file-manager] .v2-file-view-uploads>p{font-size:13px;color:var(--muted)}
.v2-files[data-file-manager] .v2-file-view-uploads>ul:empty{display:none}
.v2-files[data-file-manager] .v2-file-view-uploads ul{list-style:none;margin:0;padding:0;display:grid;grid-template-columns:repeat(auto-fit,minmax(min(300px,100%),1fr));gap:var(--space-2)}
.v2-files[data-file-manager] .v2-file-view-upload{display:grid;grid-template-columns:minmax(0,1fr) auto auto;gap:var(--space-1);padding:var(--space-2);border:1px solid var(--line);border-radius:12px;min-inline-size:0}
.v2-files[data-file-manager] .v2-file-view-upload>bdi{overflow-wrap:anywhere}
.v2-files[data-file-manager] .v2-file-view-upload>[data-xp-slot=state],.v2-files[data-file-manager] .v2-file-view-progress{grid-column:1/-1}
.v2-files[data-file-manager] .v2-file-view-progress{block-size:6px;border:1px dashed currentColor;border-radius:999px;opacity:.7}
.v2-files[data-file-manager] .v2-file-view-closed:not([hidden]){display:flex;flex-wrap:wrap;align-items:center;gap:var(--space-2)}
.v2-files[data-file-manager] .v2-file-view-closed>p{flex:1 1 240px;font-size:13px}
.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])){grid-template-columns:minmax(0,1fr)}
.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-view-details dl{grid-template-columns:repeat(auto-fit,minmax(min(180px,100%),1fr))}
.v2-directory-privacy>[data-directory-privacy-preview-wrap]{display:flex;flex-direction:column;gap:var(--space-2)}
.v2-directory-privacy>.v2-code,.v2-directory-privacy [data-directory-privacy-preview-wrap]>.v2-code{border-radius:12px}
.v2-directory-privacy [data-directory-privacy-preview]{display:block;direction:ltr;white-space:pre;overflow:auto;text-align:match-parent;text-align:-webkit-match-parent}
.v2-directory-privacy-users{display:flex;flex-direction:column;gap:16px}
.v2-directory-privacy-user{display:flex;flex-wrap:wrap;align-items:end;gap:16px}
.v2-directory-privacy-user>.v2-field{flex:1 1 8rem;display:flex;flex-direction:column;gap:8px;min-inline-size:0}
.v2-directory-privacy-user>.v2-field:has(input){flex-basis:12rem}
.v2-leech-stack{display:flex;flex-direction:column;align-items:flex-start;gap:8px;min-inline-size:0;overflow-wrap:anywhere}
.v2-files[data-file-manager]~* .v2-panel-operation-fields{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(220px,100%),1fr));gap:var(--space-2);align-items:start}
.v2-files[data-file-manager]~[data-html-editor] .v2-field{max-inline-size:560px}
.v2-files[data-file-manager]~[data-html-editor] .v2-panel-operation-actions{display:flex;flex-wrap:wrap;gap:var(--space-1)}
.v2-files iframe[data-html-frame],.v2-files[data-file-manager]~* iframe[data-html-frame]{inline-size:100%;min-block-size:320px;border:1px solid var(--line-strong);border-radius:12px}
.v2-files:dir(rtl) *,[data-ui-theme="v2"] [dir=rtl] .v2-files *,[data-ui-theme="v2"] [dir=rtl] .v2-files[data-file-manager]~* *{letter-spacing:0}
@media(prefers-reduced-motion:reduce){.v2-files :is(.v2-btn,.v2-file-views>a,[data-file-workspace-action],[data-directory-privacy-action]),.v2-files[data-file-manager]~* .v2-btn{transition-duration:0ms}}
@media(min-width:1001px){.v2-file-tree-disclosure>.v2-file-tree-pane:not([hidden]){display:flex}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden]))>.v2-file-side:not([hidden]){display:grid;grid-template-columns:minmax(0,1fr);gap:var(--space-3);align-items:start}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-view-details:not([hidden]){display:grid;grid-template-columns:minmax(0,1.2fr) minmax(0,1fr);gap:var(--space-2) var(--space-4);align-items:start}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-view-details>:not(dl,table){grid-column:1/-1}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-view-details dl{grid-template-columns:repeat(3,minmax(0,1fr))}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-side__stack:not([hidden]){display:grid;grid-template-columns:repeat(2,minmax(0,1fr));align-items:stretch}.v2-files[data-file-manager] .v2-file-details:has(>div>[data-file-editor-closed]:not([hidden])) .v2-file-side__stack>*{height:100%}}
@media(min-width:1180px){.v2-file-ribbon__row{flex-wrap:nowrap;gap:4px}.v2-file-nav-group{flex:1 1 0%;min-inline-size:0}.v2-file-location{flex:1 1 0%;min-inline-size:120px}.v2-file-toolbar{flex:0 0 auto;flex-wrap:nowrap}.v2-file-toolbar .v2-btn:not(.v2-btn--icon){padding-inline:7px;font-size:12px}.v2-file-view-switch{flex:none}}
@media(max-width:1000px){.v2-file-browser,.v2-file-details{grid-template-columns:minmax(0,1fr)}.v2-file-tree-disclosure{border-inline-end:0;border-block-end:1px solid var(--line)}.v2-file-tree-disclosure__sum{display:flex}.v2-file-tree-disclosure:not([data-mobile-open="true"])>.v2-file-tree-pane{display:none}}
@media(max-width:640px){.v2-files .v2-card:not(.v2-card--flush),.v2-files[data-file-manager] .v2-file-view-details,.v2-files[data-file-manager] .v2-file-view-uploads,.v2-files[data-file-manager] .v2-file-view-closed,.v2-file-editor{padding:var(--space-2)}.v2-files[data-file-manager]~* .v2-card{padding:8px 12px}.v2-file-canvas{min-block-size:48px}.v2-file-canvas>.v2-table-scroll{min-block-size:112px}.v2-file-canvas__hint{display:none}.v2-dropzone{padding:var(--space-2);gap:4px}.v2-file-details,.v2-file-side,.v2-file-side__stack,.v2-file-details__primary{gap:var(--space-1)}.v2-file-ribbon{padding:4px 8px}.v2-file-ribbon__row,.v2-files[data-file-manager]~* .v2-panel-operation-actions{gap:4px}.v2-file-toolbar,.v2-files[data-file-manager]~[data-html-editor] [role="toolbar"]{flex-wrap:nowrap;overflow-x:auto;max-inline-size:100%;gap:4px}.v2-files[data-file-manager] .v2-file-view-details dl{gap:2px 8px}.v2-files[data-file-manager] .v2-file-view-permissions :is(th,td,caption){padding:2px 4px;font-size:11px}.v2-files[data-file-manager]~* .v2-card__body{gap:4px}.v2-files[data-file-manager]~[data-image-tools] .v2-panel-operation-fields{grid-template-columns:repeat(2,minmax(0,1fr));gap:4px 8px}.v2-files[data-file-manager]~[data-image-tools] .v2-panel-operation-fields>:nth-child(-n+2){grid-column:1/-1}.v2-files[data-file-manager]~* iframe[data-html-frame]{min-block-size:48px;block-size:56px}.v2-files[data-file-manager]~* .v2-panel-operation-fields{gap:4px}.v2-files[data-file-manager]~* .v2-field{gap:2px}.v2-files[data-file-manager]~* .v2-field__help{font-size:11px;line-height:1.2}.v2-files[data-file-manager]~* .v2-btn{white-space:nowrap;font-size:12px;padding-inline:8px}}
@media(max-width:600px){.v2-file-nav-group{flex-wrap:wrap;flex-basis:100%}.v2-file-location{flex:1 1 100%;min-inline-size:0}.v2-file-fields{grid-template-columns:minmax(0,1fr)}.v2-file-grid{grid-template-columns:repeat(auto-fill,minmax(138px,1fr));padding:12px}.v2-files [data-file-manager-table] tr>td[data-label]{grid-column:1/-1;grid-row:auto;justify-self:stretch;display:flex;align-items:baseline;justify-content:space-between;gap:var(--space-2);text-align:end}.v2-files [data-file-manager-table] td[data-label]::before{content:attr(data-label);font-size:12px;color:var(--muted);text-align:start}.v2-files [data-file-manager-table] tbody tr:has(>td:first-child input[type=checkbox]){padding-inline-start:60px}.v2-files [data-file-manager-table] tbody tr>td:first-child:has(input[type=checkbox]){grid-column:auto;grid-row:auto;inset-inline-start:8px}.v2-files[data-leech-protection] tr{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr)}.v2-files[data-leech-protection] tr>:last-child{grid-column:1/-1}.v2-files[data-leech-protection] th:last-child{display:none}.v2-files[data-file-manager] table.v2-file-view-permissions tr{display:table-row}.v2-files[data-file-manager] table.v2-file-view-permissions :is(th,td){display:table-cell;padding:var(--space-1) 4px}.v2-files[data-file-manager] table.v2-file-view-permissions thead{position:static;inline-size:auto;block-size:auto;clip-path:none;display:table-header-group}.v2-directory-privacy table:has(>[data-directory-privacy-rows]){display:block;min-inline-size:0}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>thead{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%)}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>tbody{display:block}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>tbody>tr{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--space-2);padding:var(--space-2);border-block-start:1px solid var(--line)}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>tbody>tr:first-child{border-block-start:0}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>tbody>tr>td{display:flex;flex-direction:column;align-items:flex-start;gap:var(--space-1);min-inline-size:0;padding:0;border:0}.v2-directory-privacy table:has(>[data-directory-privacy-rows])>tbody>tr>td:is(:first-child,:last-child,[colspan]),.v2-directory-privacy [data-directory-privacy-rows]>tr>td:nth-child(3){grid-column:1/-1}.v2-directory-privacy [data-directory-privacy-rows] td[data-label]::before{content:attr(data-label);font-size:12px;color:var(--muted)}.v2-directory-privacy [data-directory-privacy-rows] td>*{max-inline-size:100%}}
`
