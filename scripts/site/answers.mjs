// The page of questions, and the same questions as the structured data and the plain text machines read.
import { SYSTEMS, cover } from './pages.mjs'

/** Every question with its answer as HTML, in the groups of the page. */
export function questionGroups(kit) {
  const { t, ltr, link, page, file, node, repository } = kit
  const word = (name) => t(`answers.links.${name}`)
  const parts = {
    commands: kit.commands(), github: link(repository, 'GitHub'),
    systems: Object.entries(SYSTEMS).map(([name, versions]) => ltr(`${name} ${versions.join(', ')}`)).join(kit.locale === 'ar' ? '، ' : '; '),
    compare: link(page('compare'), word('compare')), install: link(page('install'), word('install')), moving: link(page('moving'), word('moving')),
    status: link(file('docs/STATUS.md'), word('status')), policy: link(file('SECURITY.md'), word('policy')),
    commercial: link(file('COMMERCIAL-LICENSE.md'), word('commercial')), issues: link(`${repository}/issues`, t('questions.issues')),
  }
  return kit.groups('answers').filter((key) => !key.endsWith('.links')).map((key) => ({
    id: key.split('.')[1],
    name: t(`${key}.name`),
    questions: Object.keys(node(key)).filter((id) => id !== 'name').map((id) => ({ id, ask: t(`${key}.${id}.ask`), answer: t(`${key}.${id}.answer`, parts) })),
  }))
}

export function questionsPage(kit) {
  const { t, link } = kit
  const groups = questionGroups(kit)
  return `${cover(kit, 'answers')}
<div class="wrap parts">
<nav class="index" aria-label="${t('answers.heading')}">
${groups.map(({ id, name }) => link(`#${id}`, name)).join('\n')}
</nav>
<div>
${groups.map(({ id, name, questions }) => `<section class="answers" id="${id}">
<h2>${name}</h2>
${questions.map(({ id: question, ask, answer }) => `<article id="${id}-${question}">
<h3>${ask}</h3>
<p>${answer}</p>
</article>`).join('\n')}
</section>`).join('\n')}
</div>
</div>`
}
