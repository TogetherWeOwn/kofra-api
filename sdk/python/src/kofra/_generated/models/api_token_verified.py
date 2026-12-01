from __future__ import annotations

from collections.abc import Mapping
from typing import Any, TypeVar, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.scope import Scope
from typing import cast
import datetime






T = TypeVar("T", bound="ApiTokenVerified")



@_attrs_define
class ApiTokenVerified:
    """ 
        Attributes:
            id (str): The API token ID. The token itself is `kofra_tok_`, this ID without `tok_`, `_` and the secret.
            workspace_id (str): The workspace this token belongs to.
            scopes (list[Scope]):
            buckets (list[str] | None):
            allowed_ips (list[str] | None):
            agent (bool):
            expires_at (datetime.datetime): RFC 3339 timestamp in UTC.
     """

    id: str
    workspace_id: str
    scopes: list[Scope]
    buckets: list[str] | None
    allowed_ips: list[str] | None
    agent: bool
    expires_at: datetime.datetime
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)





    def to_dict(self) -> dict[str, Any]:
        id = self.id

        workspace_id = self.workspace_id

        scopes = []
        for scopes_item_data in self.scopes:
            scopes_item = scopes_item_data.value
            scopes.append(scopes_item)



        buckets: list[str] | None
        if isinstance(self.buckets, list):
            buckets = self.buckets


        else:
            buckets = self.buckets

        allowed_ips: list[str] | None
        if isinstance(self.allowed_ips, list):
            allowed_ips = self.allowed_ips


        else:
            allowed_ips = self.allowed_ips

        agent = self.agent

        expires_at = self.expires_at.isoformat()


        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({
            "id": id,
            "workspace_id": workspace_id,
            "scopes": scopes,
            "buckets": buckets,
            "allowed_ips": allowed_ips,
            "agent": agent,
            "expires_at": expires_at,
        })

        return field_dict



    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        id = d.pop("id")

        workspace_id = d.pop("workspace_id")

        scopes = []
        _scopes = d.pop("scopes")
        for scopes_item_data in (_scopes):
            scopes_item = Scope(scopes_item_data)



            scopes.append(scopes_item)


        def _parse_buckets(data: object) -> list[str] | None:
            if data is None:
                return data
            try:
                if not isinstance(data, list):
                    raise TypeError()
                buckets_type_0 = cast(list[str], data)

                return buckets_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(list[str] | None, data)

        buckets = _parse_buckets(d.pop("buckets"))


        def _parse_allowed_ips(data: object) -> list[str] | None:
            if data is None:
                return data
            try:
                if not isinstance(data, list):
                    raise TypeError()
                allowed_ips_type_0 = cast(list[str], data)

                return allowed_ips_type_0
            except (TypeError, ValueError, AttributeError, KeyError):
                pass
            return cast(list[str] | None, data)

        allowed_ips = _parse_allowed_ips(d.pop("allowed_ips"))


        agent = d.pop("agent")

        expires_at = datetime.datetime.fromisoformat(d.pop("expires_at"))




        api_token_verified = cls(
            id=id,
            workspace_id=workspace_id,
            scopes=scopes,
            buckets=buckets,
            allowed_ips=allowed_ips,
            agent=agent,
            expires_at=expires_at,
        )


        api_token_verified.additional_properties = d
        return api_token_verified

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> Any:
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: Any) -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
