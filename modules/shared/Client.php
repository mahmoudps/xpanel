<?php

/**
 * The billing connection of an xPanel server, for the module of every billing system. A module gives
 * its texts and the way to its log; what is sent, checked and hidden is the same for all of them.
 */

namespace Xpanel\Billing;

/** An answer of the panel that is not a success, or a panel that gave none. */
class ClientError extends \RuntimeException
{
}

/** Calls the billing connection of one xPanel server. */
class Client
{
    public const PORT = 2087;
    private const PATH = '/api/integrations/whmcs/provision';
    /** Longer than the panel's own web server waits for an answer: 750 seconds. */
    private const WAIT = 780;

    private string $host;
    private int $port;
    private string $token;

    /**
     * `$system` is the name the panel knows the billing system by, `$texts` one of the language
     * files, and `$log` takes the action, the fields sent, the answer and whether it was a success.
     */
    public function __construct(
        string $host,
        int $port,
        string $token,
        private string $system,
        private array $texts,
        private \Closure $log
    ) {
        $this->host = trim($host);
        $this->port = $port ?: self::PORT;
        $this->token = trim($token);
        if ($this->host === '') {
            throw new ClientError($this->text('errorNoHostname'));
        }
        if ($this->token === '') {
            throw new ClientError($this->text('errorNoToken'));
        }
    }

    /** The address of one of the server's panels, for a link. */
    public static function panelUrl(string $host, int $port): string
    {
        return 'https://' . trim($host) . ':' . $port . '/';
    }

    /**
     * A username for a new account that the panel accepts. It is never the same twice: a refused order
     * for the domain of another customer must not hold the username of that customer.
     */
    public static function username(string $domain): string
    {
        $letters = ltrim((string) preg_replace('/[^a-z0-9]/', '', strtolower($domain)), '0..9');
        // The panel keeps these beginnings to itself, and a username begins with a letter.
        if (preg_match('/^(systemd|test|xpanel|xwhm|xmail|$)/', $letters)) {
            $letters = "u$letters";
        }
        return substr($letters, 0, 8) . bin2hex(random_bytes(3));
    }

    public static function password(): string
    {
        return rtrim(strtr(base64_encode(random_bytes(18)), '+/', '-_'), '=');
    }

    /**
     * Sends one action and returns the answer. The panel answers `ok` only after the change is
     * made, and the same action may be sent again when the answer was lost.
     */
    public function call(string $action, array $fields = []): array
    {
        $body = ['system' => $this->system, 'action' => $action] + $fields;
        $curl = curl_init('https://' . $this->host . ':' . $this->port . self::PATH);
        curl_setopt_array($curl, [
            CURLOPT_POST => true,
            CURLOPT_POSTFIELDS => json_encode($body, JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE),
            CURLOPT_HTTPHEADER => [
                'Content-Type: application/json',
                'Accept-Language: ' . $this->texts['language'],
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
        $done = $failure === 0 && $status >= 200 && $status <= 299 && ($answer['ok'] ?? null) === true;
        $this->log($action, $body, $raw === false ? "curl $failure: $detail" : $raw, $answer, $done);

        if ($failure !== 0) {
            throw new ClientError($this->text($this->reason($failure), $this->host . ':' . $this->port, $detail));
        }
        if ($status === 401) {
            throw new ClientError($this->text('errorToken'));
        }
        if (!$done) {
            $said = is_string($answer['detail'] ?? null) ? $answer['detail'] : '';
            throw new ClientError($said !== '' ? $said : $this->text('errorAnswer', $status));
        }
        return $answer;
    }

    /** The accounts of the server, or a failure: a short list would end the services it misses. */
    public function accounts(): array
    {
        $accounts = $this->call('ListAccounts')['accounts'] ?? null;
        return is_array($accounts) ? $accounts : throw new ClientError($this->text('errorList'));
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

    /** Hands the call to the log of the billing system without the token, a password or a sign-in link. */
    private function log(string $action, array $body, string $raw, ?array $answer, bool $done): void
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
        ($this->log)($action, $body, $said, $done);
    }

    private function text(string $key, ...$values): string
    {
        return vsprintf($this->texts[$key], $values);
    }
}
