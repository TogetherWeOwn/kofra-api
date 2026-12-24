from http import HTTPStatus
from typing import Any, cast
from urllib.parse import quote

import httpx2

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.access_key_created import AccessKeyCreated
from ...models.problem import Problem
from ...types import UNSET, Unset
from typing import cast



def _get_kwargs(
    key_id: str,
    *,
    idempotency_key: str | Unset = UNSET,

) -> dict[str, Any]:
    headers: dict[str, Any] = {}
    if not isinstance(idempotency_key, Unset):
        headers["Idempotency-Key"] = idempotency_key



    

    

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/v1/keys/{key_id}/rotate".format(key_id=quote(str(key_id), safe=""),),
    }


    _kwargs["headers"] = headers
    return _kwargs



def _parse_response(*, client: AuthenticatedClient | Client, response: httpx2.Response) -> AccessKeyCreated | Problem | None:
    if response.status_code == 201:
        response_201 = AccessKeyCreated.from_dict(response.json())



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


def _build_response(*, client: AuthenticatedClient | Client, response: httpx2.Response) -> Response[AccessKeyCreated | Problem]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    key_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> Response[AccessKeyCreated | Problem]:
    """ Create a replacement access key

     Issues a new S3 access key with the source key's current grants. Update
    your clients with the new key, then revoke the source key. Both keys
    count toward the active key limit. The new secret is returned once;
    idempotent replays return `secret_access_key: null`.

    A token must cover every bucket in the source key's grants. A key
    with any `read_write` grant requires confirmation in the console.
    Tokens restricted by IP cannot issue replacements. If the source key
    has no remaining grants, create a new key with explicit grants. A key
    with limits on its paths, operations and lifetime is refused with
    `validation_failed`, because the replacement would not keep them.

    Scopes: `keys:write`.

    Args:
        key_id (str): The S3 access key ID.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AccessKeyCreated | Problem]
     """


    kwargs = _get_kwargs(
        key_id=key_id,
idempotency_key=idempotency_key,

    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)

def sync(
    key_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> AccessKeyCreated | Problem | None:
    """ Create a replacement access key

     Issues a new S3 access key with the source key's current grants. Update
    your clients with the new key, then revoke the source key. Both keys
    count toward the active key limit. The new secret is returned once;
    idempotent replays return `secret_access_key: null`.

    A token must cover every bucket in the source key's grants. A key
    with any `read_write` grant requires confirmation in the console.
    Tokens restricted by IP cannot issue replacements. If the source key
    has no remaining grants, create a new key with explicit grants. A key
    with limits on its paths, operations and lifetime is refused with
    `validation_failed`, because the replacement would not keep them.

    Scopes: `keys:write`.

    Args:
        key_id (str): The S3 access key ID.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AccessKeyCreated | Problem
     """


    return sync_detailed(
        key_id=key_id,
client=client,
idempotency_key=idempotency_key,

    ).parsed

async def asyncio_detailed(
    key_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> Response[AccessKeyCreated | Problem]:
    """ Create a replacement access key

     Issues a new S3 access key with the source key's current grants. Update
    your clients with the new key, then revoke the source key. Both keys
    count toward the active key limit. The new secret is returned once;
    idempotent replays return `secret_access_key: null`.

    A token must cover every bucket in the source key's grants. A key
    with any `read_write` grant requires confirmation in the console.
    Tokens restricted by IP cannot issue replacements. If the source key
    has no remaining grants, create a new key with explicit grants. A key
    with limits on its paths, operations and lifetime is refused with
    `validation_failed`, because the replacement would not keep them.

    Scopes: `keys:write`.

    Args:
        key_id (str): The S3 access key ID.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[AccessKeyCreated | Problem]
     """


    kwargs = _get_kwargs(
        key_id=key_id,
idempotency_key=idempotency_key,

    )

    response = await client.get_async_httpx_client().request(
        **kwargs
    )

    return _build_response(client=client, response=response)

async def asyncio(
    key_id: str,
    *,
    client: AuthenticatedClient,
    idempotency_key: str | Unset = UNSET,

) -> AccessKeyCreated | Problem | None:
    """ Create a replacement access key

     Issues a new S3 access key with the source key's current grants. Update
    your clients with the new key, then revoke the source key. Both keys
    count toward the active key limit. The new secret is returned once;
    idempotent replays return `secret_access_key: null`.

    A token must cover every bucket in the source key's grants. A key
    with any `read_write` grant requires confirmation in the console.
    Tokens restricted by IP cannot issue replacements. If the source key
    has no remaining grants, create a new key with explicit grants. A key
    with limits on its paths, operations and lifetime is refused with
    `validation_failed`, because the replacement would not keep them.

    Scopes: `keys:write`.

    Args:
        key_id (str): The S3 access key ID.
        idempotency_key (str | Unset):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx2.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        AccessKeyCreated | Problem
     """


    return (await asyncio_detailed(
        key_id=key_id,
client=client,
idempotency_key=idempotency_key,

    )).parsed
