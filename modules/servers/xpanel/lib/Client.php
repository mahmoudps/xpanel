<?php

namespace WHMCS\Module\Server\Xpanel;

/** An answer of the panel that is not a success, or a panel that gave none. */
class ClientError extends \RuntimeException
{
}

/** Calls the billing connection of one xPanel server. */
class Client
{
    private const PATH = '/api/integrations/whmcs/provision';
    private const PORT = 2087;
    /** Longer than the panel's own web server waits for an answer: 750 seconds. */
    private const WAIT = 780;

    private string $host;
    private int $port;
    private string $token;

    public function __construct(string $host, int $port, string $token)
    {
        if ($host === '') {
            throw new ClientError(self::text('errorNoHostname'));
        }
        if ($token === '') {
            throw new ClientError(self::text('errorNoToken'));
        }
        $this->host = $host;
        $this->port = $port ?: self::PORT;
        $this->token = $token;
    }

    /** The client of the server WHMCS names in the parameters of a module function. */
    public static function fromParams(array $params): self
    {
        $token = trim((string) ($params['serveraccesshash'] ?? ''));
        return new self(
            trim((string) ($params['serverhostname'] ?? '')),
            (int) ($params['serverport'] ?? 0),
            $token !== '' ? $token : trim((string) ($params['serverpassword'] ?? ''))
        );
    }

    /** The address of one of the server's panels, for a link. */
    public static function panelUrl(array $params, int $port): string
    {
        return 'https://' . trim((string) ($params['serverhostname'] ?? '')) . ':' . $port . '/';
    }

    /**
     * Sends one action and returns the answer. The panel answers `ok` only after the change is
     * made, and the same action may be sent again when the answer was lost.
     */
    public function call(string $action, array $fields = []): array
    {
        $body = ['action' => $action] + $fields;
        $curl = curl_init('https://' . $this->host . ':' . $this->port . self::PATH);
        curl_setopt_array($curl, [
            CURLOPT_POST => true,
            CURLOPT_POSTFIELDS => json_encode($body, JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE),
            CURLOPT_HTTPHEADER => [
                'Content-Type: application/json',
                'Accept-Language: ' . (self::language() === 'arabic' ? 'ar' : 'en'),
                'X-xPanel-WHMCS-Token: ' . $this->token,
            ],
            CURLOPT_RETURNTRANSFER => true,
            CURLOPT_CONNECTTIMEOUT => 15,
            CURLOPT_TIMEOUT => self::WAIT,
            CURLOPT_FOLLOWLOCATION => false,
            CURLOPT_SSL_VERIFYPEER => true,
            CURLOPT_SSL_VERIFYHOST => 2,
        ]);
        $raw = curl_exec($curl);
        $failure = curl_errno($curl);
        $detail = curl_error($curl);
        $status = (int) curl_getinfo($curl, CURLINFO_RESPONSE_CODE);
        $answer = is_string($raw) ? json_decode($raw, true) : null;
        $answer = is_array($answer) ? $answer : null;
        $this->log($action, $body, $raw === false ? "curl $failure: $detail" : $raw, $answer);

        if ($failure !== 0) {
            throw new ClientError(self::text($this->reason($failure), $this->host . ':' . $this->port, $detail));
        }
        if ($status === 401) {
            throw new ClientError(self::text('errorToken'));
        }
        if ($status < 200 || $status > 299 || ($answer['ok'] ?? null) !== true) {
            $said = is_string($answer['detail'] ?? null) ? $answer['detail'] : '';
            throw new ClientError($said !== '' ? $said : self::text('errorAnswer', $status));
        }
        return $answer;
    }

    private function reason(int $failure): string
    {
        if (in_array($failure, [CURLE_SSL_CACERT, CURLE_SSL_CACERT_BADFILE], true)) {
            return 'errorCertificate';
        }
        // The last one is a connection that broke before both sides had agreed on its encryption.
        $before = [CURLE_COULDNT_RESOLVE_HOST, CURLE_COULDNT_CONNECT, CURLE_SSL_CONNECT_ERROR];
        return in_array($failure, $before, true) ? 'errorNotReached' : 'errorAnswerLost';
    }

    /** Writes the call to the module log of WHMCS without the token, a password or a sign-in link. */
    private function log(string $action, array $body, string $raw, ?array $answer): void
    {
        $secrets = [$this->token, $body['password'] ?? '', $answer['url'] ?? ''];
        $secrets = array_values(array_filter($secrets, fn ($secret) => is_string($secret) && $secret !== ''));
        // An answer is hidden value by value: its text may write the same password in several ways.
        $said = $answer ?? [$raw];
        foreach ([&$body, &$said] as &$logged) {
            array_walk_recursive($logged, function (&$value) use ($secrets) {
                $value = is_string($value) ? str_replace($secrets, '********', $value) : $value;
            });
        }
        logModuleCall('xpanel', $action, $body, $said, '', $secrets);
    }

    /** The language of the page WHMCS is showing. */
    public static function language(): string
    {
        $name = class_exists('\Lang') ? \Lang::getName() : ($_SESSION['Language'] ?? '');
        return strtolower((string) $name) === 'arabic' ? 'arabic' : 'english';
    }

    /** Every text of the module in the language of the page. */
    public static function texts(): array
    {
        static $texts = [];
        $language = self::language();
        return $texts[$language] ??= require dirname(__DIR__) . "/lang/$language.php";
    }

    public static function text(string $key, ...$values): string
    {
        return vsprintf(self::texts()[$key], $values);
    }
}
