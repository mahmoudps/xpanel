import { LayoutDashboard } from 'lucide-react'
import { useState } from 'react'
import { Button, Dialog, SortableList, Switch } from '../../../../components/index.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { arranged, isArrangement, useRemembered, type Arrangement } from './history.ts'

export interface CardName { readonly id: string; readonly name: string }

const AS_SHIPPED: Arrangement = { order: [], hidden: [] }

/** The cards of a page in the order this person chose, the hidden ones left out, and the button to change it. */
export function useArrangement(page: string, cards: readonly CardName[]) {
  const [saved, save] = useRemembered(`${page}_cards`, AS_SHIPPED, isArrangement)
  const order = arranged(cards.map(card => card.id), saved.order)
  return {
    shown: order.filter(id => !saved.hidden.includes(id)),
    button: <Arrange cards={cards} order={order} hidden={saved.hidden} onChange={save} />,
  }
}

function Arrange({ cards, order, hidden, onChange }: {
  readonly cards: readonly CardName[]
  readonly order: readonly string[]
  readonly hidden: readonly string[]
  readonly onChange: (next: Arrangement) => void
}) {
  const { t } = useSecurityText()
  const [open, setOpen] = useState(false)
  const nameOf = (id: string) => cards.find(card => card.id === id)?.name ?? id
  return (
    <>
      <Button leadingIcon={<LayoutDashboard className="size-4" aria-hidden="true" />} onClick={() => setOpen(true)}>
        {t('xwhmSecurity.protection.arrange')}
      </Button>
      <Dialog open={open} onOpenChange={setOpen}
        title={t('xwhmSecurity.protection.arrangeCards')}
        description={t('xwhmSecurity.protection.arrangeStaysHere')}
        footer={<>
          <Button variant="secondary" disabled={!hidden.length && order.every((id, place) => id === cards[place]?.id)}
            onClick={() => onChange(AS_SHIPPED)}>
            {t('xwhmSecurity.protection.usualOrder')}
          </Button>
          <Button variant="primary" onClick={() => setOpen(false)}>{t('common.close')}</Button>
        </>}>
        <SortableList label={t('xwhmSecurity.protection.arrangeCards')} items={order} getId={id => id} getLabel={nameOf}
          onOrder={next => onChange({ order: next, hidden })}
          renderItem={id => (
            <Switch checked={!hidden.includes(id)} label={nameOf(id)}
              onCheckedChange={on => onChange({ order, hidden: on ? hidden.filter(other => other !== id) : [...hidden, id] })} />
          )} />
      </Dialog>
    </>
  )
}
