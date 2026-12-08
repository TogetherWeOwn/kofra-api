from __future__ import annotations

from collections.abc import Mapping
from typing import Any, TypeVar, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.presign_write_request_op import PresignWriteRequestOp
from ..types import UNSET, Unset






T = TypeVar("T", bound="PresignWriteRequest")



@_attrs_define
class PresignWriteRequest:
    """ 
        Attributes:
            bucket (str): 3 to 63 lowercase letters, digits or hyphens; starts and ends with a letter or digit.
            op (PresignWriteRequestOp): The change the URL makes. The `method` of the answer follows from it:
                `put` and `multipart_part` use `PUT`, `multipart_create`,
                `multipart_complete` and `delete_objects` use `POST`, and
                `multipart_abort` uses `DELETE`.
            key (str | Unset): The object key. A key that ends in `/` makes a folder. Absent for `delete_objects`.
            upload_id (str | Unset): The ID S3 gave the multipart upload. Printable ASCII without `&`, `=` or `?`.
            part_number (int | Unset): The number of the part to upload, 1 to 10000.
            expires_in_seconds (int | Unset): How long the URL stays valid, in seconds, 1 to 900 (15 minutes). Default 900.
     """

    bucket: str
    op: PresignWriteRequestOp
    key: str | Unset = UNSET
    upload_id: str | Unset = UNSET
    part_number: int | Unset = UNSET
    expires_in_seconds: int | Unset = UNSET





    def to_dict(self) -> dict[str, Any]:
        bucket = self.bucket

        op = self.op.value

        key = self.key

        upload_id = self.upload_id

        part_number = self.part_number

        expires_in_seconds = self.expires_in_seconds


        field_dict: dict[str, Any] = {}

        field_dict.update({
            "bucket": bucket,
            "op": op,
        })
        if key is not UNSET:
            field_dict["key"] = key
        if upload_id is not UNSET:
            field_dict["upload_id"] = upload_id
        if part_number is not UNSET:
            field_dict["part_number"] = part_number
        if expires_in_seconds is not UNSET:
            field_dict["expires_in_seconds"] = expires_in_seconds

        return field_dict



    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        bucket = d.pop("bucket")

        op = PresignWriteRequestOp(d.pop("op"))




        key = d.pop("key", UNSET)

        upload_id = d.pop("upload_id", UNSET)

        part_number = d.pop("part_number", UNSET)

        expires_in_seconds = d.pop("expires_in_seconds", UNSET)

        presign_write_request = cls(
            bucket=bucket,
            op=op,
            key=key,
            upload_id=upload_id,
            part_number=part_number,
            expires_in_seconds=expires_in_seconds,
        )

        return presign_write_request

