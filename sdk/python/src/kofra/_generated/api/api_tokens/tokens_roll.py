from http import HTTPStatus
from typing import Any, cast
from urllib.parse import quote

import httpx2

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.api_token_created import ApiTokenCreated
from ...models.problem import Problem
from ...types import UNSET, Unset
from typing import cast



def _get_kwargs(
    token_id: str,
    *,
    idempotency_key: str | Unset = UNSET,

) -> dict[str, Any]:
    headers: dict[str, Any] = {}
    if not isinstance(idempotency_key, Unset):
        headers["Idempotency-Key"] = idempotency_key



    

    

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/tokens/{token_id}/roll".format(token_id=quote(str(token_id), safe=""),),
    }


    _kwargs["headers"] = headers
    return _kwargs



def _parse_response(*, client: AuthenticatedClient | Client, response: httpx2.Response) -> ApiTokenCreated | Problem | None:
    if response.status_code == 201:
        response_201 = ApiTokenCreated.from_dict(response.json())



        return response_201

    if response.status_code == 400:
        response_400 = Problem.from_dict(response.json())



        return response_400

    if response.status_code == 401:
        response_401 = Problem.from_dict(response.json())



        return response_401

    if response.status_code == 403:
        response_403 = Problem.from_dict(response.json())



        return response_403

    if response.status_code == 404:
        response_404 = Problem.from_dict(response.json())



        return response_404

    if response.status_code == 409:
        response_409 = Problem.from_dict(response.json())



        return response_409

    if response.status_code == 422:
        response_422 = Problem.from_dict(response.json())



        return response_422

    if response.status_code == 429:
        response_429 = Problem.from_dict(response.json())



        return response_429

    if response.status_code == 500:
        response_500 = Problem.from_dict(response.json())



        return response_500

    if response.status_code == 503:
        response_503 = Problem.from_dict(response.json())



        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(*, client: AuthenticatedClient | Client, response: httpx2.Response) -> Response[ApiTokenCreated | Problem]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    token_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> Response[ApiTokenCreated | Problem]:
    """ Roll an API token

     Replaces one of your unexpired tokens with a token with the same
    name, scopes, restrictions and expiry. The old token stops working
    when the replacement is issued. Store the new secret when it is
    returned. If you use a separate credential to roll, replays with
    that credential return `token: null`. If you roll the bearer used
    for the request, further requests with it return 401. A bearer caller
    must cover all scopes, buckets, addresses and the expiry of the token
    being rolled.

    Scopes: `tokens:write`.

    Args:
        token_id (str): The API token ID. The token itself is `kofra_tok_`, this ID without
            `tok_`, `_` and the secret.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ApiTokenCreated | Problem]
     """


    kwargs = _get_kwargs(
        token_id=token_id,
idempotency_key=idempotency_key,

    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)

def sync(
    token_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> ApiTokenCreated | Problem | None:
    """ Roll an API token

     Replaces one of your unexpired tokens with a token with the same
    name, scopes, restrictions and expiry. The old token stops working
    when the replacement is issued. Store the new secret when it is
    returned. If you use a separate credential to roll, replays with
    that credential return `token: null`. If you roll the bearer used
    for the request, further requests with it return 401. A bearer caller
    must cover all scopes, buckets, addresses and the expiry of the token
    being rolled.

    Scopes: `tokens:write`.

    Args:
        token_id (str): The API token ID. The token itself is `kofra_tok_`, this ID without
            `tok_`, `_` and the secret.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ApiTokenCreated | Problem
     """


    return sync_detailed(
        token_id=token_id,
client=client,
idempotency_key=idempotency_key,

    ).parsed

async def asyncio_detailed(
    token_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> Response[ApiTokenCreated | Problem]:
    """ Roll an API token

     Replaces one of your unexpired tokens with a token with the same
    name, scopes, restrictions and expiry. The old token stops working
    when the replacement is issued. Store the new secret when it is
    returned. If you use a separate credential to roll, replays with
    that credential return `token: null`. If you roll the bearer used
    for the request, further requests with it return 401. A bearer caller
    must cover all scopes, buckets, addresses and the expiry of the token
    being rolled.

    Scopes: `tokens:write`.

    Args:
        token_id (str): The API token ID. The token itself is `kofra_tok_`, this ID without
            `tok_`, `_` and the secret.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[ApiTokenCreated | Problem]
     """


    kwargs = _get_kwargs(
        token_id=token_id,
idempotency_key=idempotency_key,

    )

    response = await client.get_async_httpx_client().request(
        **kwargs
    )

    return _build_response(client=client, response=response)

async def asyncio(
    token_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> ApiTokenCreated | Problem | None:
    """ Roll an API token

     Replaces one of your unexpired tokens with a token with the same
    name, scopes, restrictions and expiry. The old token stops working
    when the replacement is issued. Store the new secret when it is
    returned. If you use a separate credential to roll, replays with
    that credential return `token: null`. If you roll the bearer used
    for the request, further requests with it return 401. A bearer caller
    must cover all scopes, buckets, addresses and the expiry of the token
    being rolled.

    Scopes: `tokens:write`.

    Args:
        token_id (str): The API token ID. The token itself is `kofra_tok_`, this ID without
            `tok_`, `_` and the secret.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        ApiTokenCreated | Problem
     """


    return (await asyncio_detailed(
        token_id=token_id,
client=client,
idempotency_key=idempotency_key,

    )).parsed
