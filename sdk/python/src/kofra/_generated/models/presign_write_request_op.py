from enum import StrEnum

class PresignWriteRequestOp(StrEnum):
    DELETE_OBJECTS = "delete_objects"
    MULTIPART_ABORT = "multipart_abort"
    MULTIPART_COMPLETE = "multipart_complete"
    MULTIPART_CREATE = "multipart_create"
    MULTIPART_PART = "multipart_part"
    PUT = "put"

    def __str__(self) -> str:
        return str(self.value)
