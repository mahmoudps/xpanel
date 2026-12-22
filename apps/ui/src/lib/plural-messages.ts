// `{count, plural, one {# plan} other {# plans}}`, as ICU writes it: a form may hold other placeholders, never a plural.
const PLURAL_RE = /\{(\w+), plural,((?: [a-z]+ \{(?:[^{}]|\{\w+\})*\})+)\}/g
const FORM_RE = /([a-z]+) \{((?:[^{}]|\{\w+\})*)\}/g

/** Puts what `choose` answers in the place of each plural of a message: its value's name and its forms by category. */
export function replacePlurals(message: string, choose: (name: string, forms: ReadonlyMap<string, string>) => string): string {
  return message.replace(PLURAL_RE, (_match, name: string, forms: string) =>
    choose(name, new Map(Array.from(forms.matchAll(FORM_RE), ([, category = '', text = '']) => [category, text]))))
}
