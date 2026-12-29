import { useState, type FormEvent } from 'react'
import { Button } from '../../components/Button.tsx'
import { ApiError, apiPost, type SecurityQuestionPrompt } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import type { LoginSuccessResponse } from '../../lib/types.ts'
import { AuthFailure, AuthField, useAuthFields } from './AuthField.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export interface SecurityQuestionsChallengeProps {
  readonly username: string
  readonly password: string
  readonly externalSignIn?: boolean
  readonly questions: readonly SecurityQuestionPrompt[]
  readonly onCancel: () => void
  readonly onSuccess: (res: LoginSuccessResponse) => Promise<void>
}

const fieldName = (question: SecurityQuestionPrompt) => `answer-${question.position}`

/** The sign-in step an unverified address adds after the password. */
export function SecurityQuestionsChallenge({
  username,
  password,
  externalSignIn = false,
  questions,
  onCancel,
  onSuccess,
}: SecurityQuestionsChallengeProps) {
  const { t } = useI18n()
  const [answers, setAnswers] = useState<Record<string, string>>({})
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const answerOf = (question: SecurityQuestionPrompt) => answers[fieldName(question)] ?? ''
  const fields = useAuthFields(
    Object.fromEntries(questions.map(q => [fieldName(q), answerOf(q).trim() ? null : t('auth.answerRequired')])),
  )

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (submitting || !fields.validate(event.currentTarget)) return
    setSubmitting(true)
    setError(null)
    try {
      const payload = externalSignIn
        ? { external: true, securityAnswers: questions.map(answerOf) }
        : { username, password, securityAnswers: questions.map(answerOf) }
      await onSuccess(
        await apiPost<LoginSuccessResponse>(
          '/api/auth/login',
          payload,
          { silentAuth: true },
        ),
      )
    } catch (err) {
      setAnswers({})
      setError(
        err instanceof ApiError
          ? { message: err.message, unknownOutcome: err.unknownOutcome }
          : { message: t('states.errorDefaultBody'), unknownOutcome: false },
      )
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <AuthLayout title={t('auth.questionsTitle')} subtitle={t('auth.questionsSubtitle')}>
      <form className="ds-form" aria-busy={submitting} onSubmit={event => { void handleSubmit(event) }} noValidate>
        <AuthFailure title={t('auth.answersFailed')} error={error} />
        {questions.map((question, index) => (
          <AuthField
            key={question.position}
            {...fields.field(fieldName(question))}
            label={question.question}
            type="password"
            autoComplete="off"
            value={answerOf(question)}
            onChange={event => {
              const { value } = event.target
              setAnswers(previous => ({ ...previous, [fieldName(question)]: value }))
            }}
            disabled={submitting}
            autoFocus={index === 0}
          />
        ))}
        <Button type="submit" variant="primary" size="lg" loading={submitting} disabled={submitting} className="w-full">
          {submitting ? t('auth.verifying') : t('auth.verifyButton')}
        </Button>
        <Button type="button" variant="ghost" size="sm" onClick={onCancel} disabled={submitting}>
          {t('auth.backToSignIn')}
        </Button>
      </form>
    </AuthLayout>
  )
}
