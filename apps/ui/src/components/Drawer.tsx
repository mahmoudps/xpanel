import { DialogPanel, type DialogProps } from './Dialog.tsx'

export type DrawerProps = DialogProps

export function Drawer(props: DrawerProps) {
  return <DialogPanel {...props} drawer />
}
